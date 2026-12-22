//! APOLLO looks for PlayStation 2 games in Browse & Play: choose a look,
//! Preview exactly which PCSX2 settings change, Apply, press Play, Undo.
//!
//! The settings are written into PCSX2's own per-game settings file for this
//! game (core [`archivefs_core::apollo::pcsx2`] does the work). The person's
//! audio routing, on-screen display, patches and PCSX2's global settings are
//! never touched, and Undo keeps any change they made themselves since.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use archivefs_core::apollo::pcsx2::{
    self, GameWeight, GpuTier, Pcsx2Stores, PreviewRow, Ps2Context, Ps2Look,
};
use archivefs_core::game_identity::inspect_game_identity;
use archivefs_core::patch_manager::{Pcsx2GameIdentity, Pcsx2IdentityState};
use eframe::egui;

use crate::ui::components::{StatusTone, banner};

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
}

enum Setup {
    Running(Receiver<Result<Ps2Setup, String>>),
    Ready(Result<Ps2Setup, String>),
}

#[derive(Default)]
pub(super) struct Ps2StyleState {
    game: Option<i64>,
    setup: Option<Setup>,
    /// `None` = leave PCSX2's settings for this game alone.
    look: Option<Ps2Look>,
    low_latency_audio: bool,
    keep_mine: bool,
    preview: Option<Result<Vec<PreviewRow>, String>>,
    message: Option<(StatusTone, String)>,
}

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

/// The PCSX2 program EmuWiz uses and its settings folder, without looking at
/// any game: the override from Emulator Setup, else `~/.local/bin/pcsx2-qt`.
pub(super) fn installation() -> Result<(PathBuf, PathBuf), String> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or("HOME is not set")?;
    let override_file = archivefs_core::app_dirs::config_path("pcsx2_executable_override.txt")
        .map_err(|e| e.to_string())?;
    let executable = std::fs::read_to_string(&override_file)
        .ok()
        .and_then(|t| t.lines().next().map(|l| PathBuf::from(l.trim())))
        .filter(|p| p.is_file())
        .or_else(|| {
            let p = home.join(".local/bin/pcsx2-qt");
            p.is_file().then_some(p)
        })
        .ok_or("EmuWiz does not know which PCSX2 to use yet. Set it up in Emulator Setup.")?;
    // Same environment rules as the rest of the PCSX2 pages (custom XDG_CONFIG_HOME).
    let xdg_config_home =
        archivefs_core::patch_manager::Pcsx2ProfileDiscoveryRoots::from_environment()
            .map(|roots| roots.xdg_config_home)
            .unwrap_or_else(|_| home.join(".config"));
    let data_dir = pcsx2::data_dir_for(&executable, &home, &xdg_config_home)
        .ok_or("PCSX2's settings folder could not be found.")?;
    Ok((executable, data_dir))
}

/// The PCSX2 Play uses (the person's chosen program, never switched), the
/// game's verified identity, and the sizing facts. Reads one game file.
pub(super) fn discover(path: &Path, title: &str) -> Result<Ps2Setup, String> {
    let (executable, data_dir) = installation()?;
    let report = inspect_game_identity(path, Some("ps2"));
    let identity = Pcsx2GameIdentity::from_report(title, &report);
    let (Pcsx2IdentityState::Verified, Some(serial), Some(crc)) =
        (identity.state, identity.serial, identity.executable_crc)
    else {
        return Err("EmuWiz could not verify this game's PlayStation 2 serial and checksum, so it cannot pick PCSX2's settings file for it.".into());
    };
    let game_ini = pcsx2::game_ini_path(&data_dir, &serial, &crc)?;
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
        "OutputLatencyMinimal" => "Low-latency audio",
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
            Ok(found) => state.setup = Some(Setup::Ready(found)),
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
        Some(Setup::Ready(Ok(setup))) => setup.clone(),
        Some(Setup::Ready(Err(reason))) => {
            banner(
                ui,
                "PlayStation 2 looks are not available for this game",
                reason,
                StatusTone::Info,
            );
            return;
        }
        _ => return,
    };
    let stores = match stores() {
        Ok(s) => s,
        Err(e) => {
            ui.label(format!("EmuWiz's settings folder is unavailable: {e}"));
            return;
        }
    };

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

    let mut changed = state.preview.is_none();
    if ui
        .radio(
            state.look.is_none(),
            "Leave this game's PCSX2 settings alone",
        )
        .clicked()
    {
        state.look = None;
        changed = true;
    }
    for look in Ps2Look::ALL {
        ui.horizontal_wrapped(|ui| {
            if ui.radio(state.look == Some(look), look.label()).clicked() {
                state.look = Some(look);
                changed = true;
            }
            ui.label(egui::RichText::new(look.summary()).weak());
        });
    }
    changed |= ui
        .checkbox(&mut state.low_latency_audio, "Low-latency audio")
        .on_hover_text(
            "Lowers audio delay. Your audio output, device and surround settings are not changed.",
        )
        .changed();
    changed |= ui
        .checkbox(
            &mut state.keep_mine,
            "Keep values I have already set for this game",
        )
        .on_hover_text("Skips any setting this game's PCSX2 file already has.")
        .changed();
    if changed {
        let plan = pcsx2::plan(state.look, state.low_latency_audio, setup.context);
        state.preview = Some(pcsx2::preview(&setup.game_ini, &plan));
    }

    ui.add_space(4.0);
    ui.label(egui::RichText::new("Preview").strong());
    match &state.preview {
        Some(Ok(rows)) if rows.is_empty() => {
            ui.label("Nothing would change.");
        }
        Some(Ok(rows)) => {
            // One wrapping entry per setting (not a table): the side panel is
            // narrow and a table clips its right-hand columns.
            ui.push_id(("apollo_ps2_preview", game_id), |ui| {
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
                    ui.add_space(2.0);
                }
            });
        }
        Some(Err(error)) => {
            ui.label(
                egui::RichText::new(format!(
                    "This game's settings file can't be changed safely: {error}"
                ))
                .color(ui.visuals().warn_fg_color),
            );
        }
        None => {}
    }

    let blocked = matches!(state.preview, Some(Err(_)));
    ui.small("Your audio output, on-screen display, patches and PCSX2's global settings are never changed. Close PCSX2 before applying, then press Play.");
    ui.horizontal_wrapped(|ui| {
        let nothing = state.look.is_none() && !state.low_latency_audio;
        if ui
            .add_enabled(!blocked && !nothing, egui::Button::new("Apply"))
            .on_hover_text("Backs up this game's PCSX2 settings file, then saves the changes above.")
            .clicked()
        {
            let plan = pcsx2::plan(state.look, state.low_latency_audio, setup.context);
            state.message = Some(
                match pcsx2::apply(&stores, &setup.game_ini, state.look, &plan, state.keep_mine) {
                    Ok(r) if r.written == 0 => (
                        StatusTone::Info,
                        "Nothing needed changing: PCSX2 already has these settings.".into(),
                    ),
                    Ok(r) => (
                        StatusTone::Success,
                        format!(
                            "{} setting(s) saved for this game. Press Play to see them.{}",
                            r.written,
                            r.backup
                                .map(|b| format!(" The file as it was is kept at {}.", b.display()))
                                .unwrap_or_default()
                        ),
                    ),
                    Err(e) => (StatusTone::Blocked, format!("Nothing was changed: {e}")),
                },
            );
            state.preview = None;
        }
        if ui
            .add_enabled(
                pcsx2::can_undo(&stores, &setup.game_ini),
                egui::Button::new("Undo last change"),
            )
            .on_hover_text("Puts back what these settings were before Apply. Anything you changed yourself since stays as you set it.")
            .clicked()
        {
            state.message = Some(match pcsx2::undo(&stores, &setup.game_ini) {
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
                Ok(None) => (StatusTone::Info, "Nothing to undo.".into()),
                Err(e) => (StatusTone::Blocked, format!("Undo failed: {e}")),
            });
            state.preview = None;
        }
    });
    if let Some((tone, text)) = &state.message {
        let colour = match tone {
            StatusTone::Blocked | StatusTone::Warning => ui.visuals().warn_fg_color,
            _ => ui.visuals().text_color(),
        };
        ui.label(egui::RichText::new(text).color(colour));
    }
    if let Some(adapter) = &setup.adapter {
        ui.small(format!("Graphics card PCSX2 uses: {adapter}"));
    }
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
