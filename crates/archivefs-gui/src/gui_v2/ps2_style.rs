//! APOLLO looks for PlayStation 2 games in Browse & Play: choose a look,
//! Preview exactly which PCSX2 settings change, Apply, press Play, Undo.
//!
//! The settings are written into PCSX2's own per-game settings file for this
//! game (core [`archivefs_core::apollo::pcsx2`] does the work). The person's
//! audio routing, on-screen display, patches and PCSX2's global settings are
//! never touched, and Undo keeps any change they made themselves since.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use archivefs_core::apollo::pcsx2::controller::{installation_version, pcsx2_run_state};
use archivefs_core::apollo::pcsx2::{
    self, GameWeight, GpuTier, Pcsx2Stores, PreviewRow, Ps2Context, Ps2Look,
};
use archivefs_core::game_identity::inspect_game_identity;
use archivefs_core::patch_manager::{Pcsx2GameIdentity, Pcsx2IdentityState};
use eframe::egui;

use crate::ui::components::{StatusTone, banner, technical_details};

/// Everything the panel needs about one game, found off the interface thread.
#[derive(Debug, Clone)]
pub(super) struct Ps2Setup {
    pub(super) game_ini: PathBuf,
    pub(super) serial: String,
    pub(super) crc: String,
    pub(super) data_dir: PathBuf,
    pub(super) executable: PathBuf,
    context: Ps2Context,
    adapter: Option<String>,
    stores: Pcsx2Stores,
    /// The program for the running check; `None` for a Flatpak launcher.
    program: Option<PathBuf>,
    /// The settings file Undo would act on, read when the panel opened and
    /// after each Apply or Undo (never in the redraw).
    undo_target: Option<PathBuf>,
}

enum Setup {
    Running(Receiver<Result<Ps2Setup, String>>),
    Ready(Result<Box<Ps2Setup>, String>),
}

#[derive(Default)]
pub(super) struct Ps2StyleState {
    /// Set by the "Open Emulator Setup" button; the page drains it next frame.
    pub(super) open_setup: bool,
    game: Option<i64>,
    setup: Option<Setup>,
    /// `None` = leave PCSX2's settings for this game alone.
    look: Option<Ps2Look>,
    keep_mine: bool,
    preview: Option<Result<Vec<PreviewRow>, String>>,
    preview_job: Option<Receiver<Result<Vec<PreviewRow>, String>>>,
    message: Option<(StatusTone, String)>,
    job: Option<Receiver<(StatusTone, String, Option<PathBuf>)>>,
    undo_target: Option<Option<PathBuf>>,
}

/// Whether the PlayStation 2 picture-style panel can be reached. OFF in
/// dev.10.7 (ORACLE 2026-12-25) until a non-author has seen it work through
/// EmuWiz in a window; then `true` in a one-line commit. The code stays.
/// (The PS2 enhancements and controller panels are not governed by this.)
pub(super) const PS2_STYLES_SHOWN: bool = false;

pub(super) fn applies_to_platform(platform: &str) -> bool {
    let p = platform.to_ascii_lowercase();
    p.contains("playstation 2") || p.contains("ps2")
}

fn stores() -> Result<Pcsx2Stores, String> {
    Ok(Pcsx2Stores {
        journal: archivefs_core::app_dirs::data_path("pcsx2-style-journal.json")
            .map_err(|e| e.to_string())?,
        backups: archivefs_core::app_dirs::data_path("pcsx2-settings-backups")
            .map_err(|e| e.to_string())?,
    })
}

/// The PCSX2 Play starts, from the same profile discovery and launch binding
/// Play uses and the player's saved choice. When more than one could start
/// and the choice does not settle it, this is an error and no panel applies.
pub(super) fn installation() -> Result<pcsx2::installation::PlayInstallation, String> {
    pcsx2::installation::play_installation()
}

/// The PCSX2 Play uses (the person's chosen program, never switched), the
/// game's verified identity, and the sizing facts. Reads one game file.
pub(super) fn discover(path: &Path, title: &str) -> Result<Ps2Setup, String> {
    let found = installation()?;
    pcsx2::styles_supported(installation_version(
        &found,
        &super::controller_panel::flatpak_roots(),
    ))?;
    pcsx2::require_started(&found.config_dir)?;
    let program = (!pcsx2::launches_flatpak(&found.executable)).then(|| found.executable.clone());
    let (executable, data_dir) = (found.executable, found.config_dir);
    let report = inspect_game_identity(path, Some("ps2"));
    let identity = Pcsx2GameIdentity::from_report(title, &report);
    let (Pcsx2IdentityState::Verified, Some(serial), Some(crc)) =
        (identity.state, identity.serial, identity.executable_crc)
    else {
        return Err("EmuWiz could not verify this game's PlayStation 2 serial and checksum, so it cannot pick PCSX2's settings file for it. The game plays with PCSX2's own settings.".into());
    };
    let game_ini = pcsx2::game_ini_path(&data_dir, &serial, &crc)?;
    let stores = stores()?;
    let undo_target = pcsx2::undo_target(&stores, &game_ini);
    let crc = crc.to_ascii_uppercase();
    let adapter = pcsx2::recorded_adapter(&data_dir);
    let gpu = adapter
        .as_deref()
        .map_or(GpuTier::Mid, GpuTier::from_adapter);
    Ok(Ps2Setup {
        game_ini,
        context: Ps2Context {
            gpu,
            weight: pcsx2::game_weight_for_serial(&serial),
            basis: pcsx2::weight_basis_for_serial(&serial),
        },
        serial,
        crc,
        data_dir,
        executable,
        adapter,
        stores,
        program,
        undo_target,
    })
}

fn label(key: &str) -> &str {
    match key {
        "upscale_multiplier" => "Resolution (× the console's)",
        "filter" => "Texture filtering",
        "TriFilter" => "Trilinear filtering",
        "MaxAnisotropy" => "Anisotropic filtering",
        "fxaa" => "FXAA edge smoothing",
        "CASMode" => "Contrast adaptive sharpening",
        "CASSharpness" => "Sharpening strength",
        "accurate_blending_unit" => "Blending accuracy",
        "texture_preloading" => "Texture preloading",
        other => other,
    }
}

pub(super) fn show(
    ui: &mut egui::Ui,
    state: &mut Ps2StyleState,
    game_id: i64,
    path: &Path,
    title: &str,
) {
    if state.game != Some(game_id) {
        *state = Ps2StyleState {
            game: Some(game_id),
            keep_mine: true,
            ..Ps2StyleState::default()
        };
    }
    if state.setup.is_none() {
        let (tx, rx) = mpsc::channel();
        let (path, title, ctx) = (path.to_path_buf(), title.to_string(), ui.ctx().clone());
        std::thread::Builder::new()
            .name("apollo-pcsx2-discovery".into())
            .spawn(move || {
                let _ = tx.send(discover(&path, &title));
                ctx.request_repaint();
            })
            .ok();
        state.setup = Some(Setup::Running(rx));
    }
    if let Some(Setup::Running(rx)) = &state.setup {
        match rx.try_recv() {
            Ok(found) => state.setup = Some(Setup::Ready(found.map(Box::new))),
            Err(TryRecvError::Disconnected) => {
                state.setup = Some(Setup::Ready(Err("The check did not finish.".into())));
            }
            Err(TryRecvError::Empty) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Checking this game and your PCSX2…");
                });
                return;
            }
        }
    }
    let setup = match &state.setup {
        Some(Setup::Ready(Ok(setup))) => (**setup).clone(),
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
            Ok((tone, text, undo_target)) => {
                state.message = Some((tone, text));
                state.undo_target = Some(undo_target);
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

    let mut changed = false;
    if ui
        .radio(state.look.is_none(), "PCSX2's own settings")
        .on_hover_text("Play with your own emulator settings, unchanged.")
        .clicked()
    {
        state.look = None;
        changed = true;
    }
    for look in Ps2Look::ALL {
        if ui.radio(state.look == Some(look), look.label()).clicked() {
            state.look = Some(look);
            changed = true;
        }
        // Under its name, so it wraps inside a narrow side panel.
        ui.indent(look.label(), |ui| {
            ui.label(egui::RichText::new(look.summary()).weak());
        });
    }
    changed |= ui
        .checkbox(&mut state.keep_mine, "Keep my own settings for this game")
        .on_hover_text(
            "Leaves any setting this game's PCSX2 file already has exactly as you set it.",
        )
        .changed();
    let plan = pcsx2::plan(state.look, setup.context);
    // The file is looked at on a worker thread, once per change, never in the
    // redraw.
    if changed || (state.preview.is_none() && state.preview_job.is_none()) {
        let (tx, rx) = mpsc::channel();
        let (stores, game_ini, plan, ctx) = (
            stores.clone(),
            setup.game_ini.clone(),
            plan.clone(),
            ui.ctx().clone(),
        );
        std::thread::Builder::new()
            .name("apollo-pcsx2-preview".into())
            .spawn(move || {
                let _ = tx.send(pcsx2::preview(&stores, &game_ini, &plan));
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
        && state.keep_mine
        && rows.iter().any(|r| r.overrides_yours)
    {
        let own: Vec<&str> = rows
            .iter()
            .filter(|r| r.overrides_yours)
            .map(|r| label(r.key))
            .collect();
        ui.label(format!(
            "Your own settings for this game in PCSX2 already set the {}. They are kept as you set them.",
            own.join(" and the ")
        ));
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
    ui.small("Only picture settings for this game are written; your audio output, on-screen display, patches and PCSX2's global settings are never changed. Close PCSX2 before applying; the style applies from the next start of the game. Undo belongs to the PCSX2 folder used at the time of Apply.");
    let undo_target = state
        .undo_target
        .clone()
        .unwrap_or_else(|| setup.undo_target.clone());
    ui.horizontal_wrapped(|ui| {
        let nothing = state.look.is_none();
        if ui
            .add_enabled(!blocked && !nothing, egui::Button::new("Apply"))
            .on_hover_text("Saves the style into this game's PCSX2 settings, after backing them up. Press Play to see it.")
            .clicked()
        {
            let (tx, rx) = mpsc::channel();
            let (stores, setup, look, keep, ctx) = (
                stores.clone(),
                setup.clone(),
                state.look,
                state.keep_mine,
                ui.ctx().clone(),
            );
            std::thread::Builder::new()
                .name("apollo-pcsx2-apply".into())
                .spawn(move || {
                    let plan = pcsx2::plan(look, setup.context);
                    let run = || pcsx2_run_state(setup.program.as_deref());
                    let outcome = match pcsx2::apply(&stores, &setup.game_ini, look, &plan, keep, &run) {
                        Ok(r) if r.written == 0 && !r.kept_yours.is_empty() => (
                            StatusTone::Info,
                            format!(
                                "Nothing was changed: your own values for {} are kept. Untick \"Keep my own settings for this game\" to replace them.",
                                r.kept_yours.join(", ")
                            ),
                        ),
                        Ok(r) if r.written == 0 => (
                            StatusTone::Info,
                            "Nothing needed changing: PCSX2 already has this style.".to_string(),
                        ),
                        Ok(r) => (
                            StatusTone::Success,
                            format!(
                                "{} applied to this game. Press Play to see it.{}",
                                look.map_or("The style", Ps2Look::label),
                                r.backup
                                    .map(|b| format!(" The file as it was is kept at {}.", b.display()))
                                    .unwrap_or_default()
                            ),
                        ),
                        Err(e) => (StatusTone::Blocked, format!("Nothing was changed: {e}")),
                    };
                    let target = pcsx2::undo_target(&stores, &setup.game_ini);
                    let _ = tx.send((outcome.0, outcome.1, target));
                    ctx.request_repaint();
                })
                .ok();
            state.job = Some(rx);
        }
        if ui
            .add_enabled(
                undo_target.is_some() && state.job.is_none(),
                egui::Button::new("Undo last change"),
            )
            .on_hover_text("Puts back what these settings were before Apply. Anything you changed yourself since stays as you set it.")
            .clicked()
            && let Some(undo_ini) = undo_target.clone()
        {
            let (tx, rx) = mpsc::channel();
            let (stores, setup, ctx) = (stores.clone(), setup.clone(), ui.ctx().clone());
            std::thread::Builder::new()
                .name("apollo-pcsx2-undo".into())
                .spawn(move || {
                    let run = || pcsx2_run_state(setup.program.as_deref());
                    let outcome = match pcsx2::undo(&stores, &undo_ini, &run) {
                        Ok(Some(r)) if r.kept_as_you_set.is_empty() => (
                            StatusTone::Success,
                            format!("Undone: {} setting(s) put back.", r.restored),
                        ),
                        Ok(Some(r)) => (
                            StatusTone::Success,
                            format!(
                                "Undone: {} put back. Kept as you set them: {}.",
                                r.restored,
                                r.kept_as_you_set.iter().map(|k| label(k)).collect::<Vec<_>>().join(", ")
                            ),
                        ),
                        Ok(None) => (StatusTone::Info, "Nothing to undo.".to_string()),
                        Err(e) => (StatusTone::Blocked, format!("Undo failed: {e}")),
                    };
                    let target = pcsx2::undo_target(&stores, &setup.game_ini);
                    let _ = tx.send((outcome.0, outcome.1, target));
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

    technical_details(ui, ("apollo_ps2_details", game_id), |ui| {
        ui.label(format!(
            "Saved in PCSX2's own settings for this game ({}).",
            setup.serial
        ));
        ui.label(egui::RichText::new(pcsx2::explain(setup.context)).weak());
        if setup.context.weight == GameWeight::Heavy
            && setup.context.basis == pcsx2::WeightBasis::Estimated
        {
            ui.small("This game is thought to be demanding, so sizes below allow for that. This is an estimate until it has been measured on your computer.");
        }
        if let Some(adapter) = &setup.adapter {
            ui.small(format!("Graphics card PCSX2 uses: {adapter}"));
        }
        match &state.preview {
            Some(Ok(rows)) if rows.is_empty() => {
                ui.label("Nothing would change.");
            }
            Some(Ok(rows)) => {
                for row in rows {
                    let now = row.current.as_deref().unwrap_or("PCSX2's own");
                    let new = if row.unchanged {
                        format!("{} (same)", row.new)
                    } else if row.overrides_yours && !state.keep_mine {
                        format!("{} (replaces your value)", row.new)
                    } else if row.overrides_yours {
                        format!("{} (skipped: yours kept)", row.new)
                    } else {
                        row.new.clone()
                    };
                    ui.label(egui::RichText::new(label(row.key)).strong());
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
    fn the_panel_belongs_to_playstation_2_only() {
        assert!(applies_to_platform("Sony - PlayStation 2"));
        assert!(applies_to_platform("PS2"));
        assert!(!applies_to_platform("Sony - PlayStation"));
        assert!(!applies_to_platform("Commodore Amiga"));
    }

    #[test]
    fn every_written_setting_has_a_plain_name() {
        for (_, key) in archivefs_core::apollo::pcsx2::TUNING_KEYS {
            assert_ne!(label(key), *key, "{key} has no plain-language name");
        }
    }
}
