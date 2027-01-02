//! The Enhancements panel for one game: the patches PCSX2 already has for it
//! (widescreen, frame rate and others) found on this computer, with Preview,
//! Apply and Undo.
//!
//! Draws nothing at all unless the game has at least one patch for its exact
//! version. Every file is read on a worker thread, never while drawing. It
//! never changes Play: it only switches patches on in PCSX2's own settings for
//! this game, and Undo puts the file back.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use archivefs_core::apollo::pcsx2::{Pcsx2Stores, patches};
use archivefs_core::enhancements::{Confidence, EnhancementList, EnhancementState};
use eframe::egui;

use super::ps2_style;
use crate::ui::page_kit::{self, Chip};

/// What the worker found for one game.
#[derive(Debug, Clone)]
struct View {
    list: EnhancementList,
    game_ini: PathBuf,
    global_ini: Option<PathBuf>,
    can_undo: bool,
    /// The file the journal says Undo must act on (maybe another PCSX2's).
    undo_ini: Option<PathBuf>,
}

enum Message {
    Loaded(Result<View, String>),
    Previewed(Result<patches::PatchPreview, String>),
    Done(Result<String, String>),
}

#[derive(Default)]
pub(super) struct EnhancementsState {
    game: Option<i64>,
    view: Option<Result<View, String>>,
    loading: bool,
    selected: BTreeSet<String>,
    preview: Option<Result<patches::PatchPreview, String>>,
    message: Option<(bool, String)>,
    working: bool,
    rx: Option<Receiver<Message>>,
}

pub(super) fn applies_to_platform(platform: &str) -> bool {
    ps2_style::applies_to_platform(platform)
}

fn stores() -> Result<Pcsx2Stores, String> {
    Ok(Pcsx2Stores {
        journal: archivefs_core::app_dirs::data_path("pcsx2-style-journal.json")
            .map_err(|e| e.to_string())?,
        backups: archivefs_core::app_dirs::data_path("pcsx2-settings-backups")
            .map_err(|e| e.to_string())?,
    })
}

fn installations() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(dir) = std::env::var_os("FLATPAK_USER_DIR") {
        roots.push(PathBuf::from(dir));
    } else if let Some(home) = std::env::var_os("HOME") {
        roots.push(PathBuf::from(home).join(".local/share/flatpak"));
    }
    roots.push(PathBuf::from("/var/lib/flatpak"));
    roots
}

/// Finds this game's patches and reads which are on. Runs off the interface
/// thread.
fn load(path: &Path, title: &str) -> Result<View, String> {
    let setup = ps2_style::discover(path, title)?;
    let found = patches::find_patches(
        &setup.data_dir,
        &patches::bundle_paths(&setup.executable, &installations()),
        &setup.serial,
        &setup.crc,
    );
    let game_text = std::fs::read_to_string(&setup.game_ini).ok();
    // Some PCSX2 profiles keep the global file at the root of the folder.
    let modern = setup.data_dir.join("inis/PCSX2.ini");
    let global_ini = if modern.is_file() {
        modern
    } else {
        setup.data_dir.join("PCSX2.ini")
    };
    let global_text = std::fs::read_to_string(&global_ini).ok();
    let list = patches::enhancement_list(&found, game_text.as_deref(), global_text.as_deref())?;
    let stores = stores()?;
    Ok(View {
        list,
        undo_ini: patches::undo_target(&stores, &setup.game_ini),
        can_undo: patches::undo_target(&stores, &setup.game_ini).is_some(),
        game_ini: setup.game_ini,
        global_ini: global_ini.is_file().then_some(global_ini),
    })
}

fn spawn(
    state: &mut EnhancementsState,
    ctx: &egui::Context,
    job: impl FnOnce() -> Message + Send + 'static,
) {
    let (tx, rx) = mpsc::channel();
    let ctx = ctx.clone();
    std::thread::Builder::new()
        .name("apollo-enhancements".into())
        .spawn(move || {
            let _ = tx.send(job());
            ctx.request_repaint();
        })
        .ok();
    state.rx = Some(rx);
}

fn poll(state: &mut EnhancementsState) {
    let Some(rx) = &state.rx else { return };
    match rx.try_recv() {
        Ok(Message::Loaded(view)) => {
            state.loading = false;
            state.view = Some(view);
            state.rx = None;
        }
        Ok(Message::Previewed(preview)) => {
            state.working = false;
            state.preview = Some(preview);
            state.rx = None;
        }
        Ok(Message::Done(result)) => {
            state.working = false;
            state.rx = None;
            state.preview = None;
            state.selected.clear();
            state.message = Some(match result {
                Ok(text) => (true, text),
                Err(text) => (false, text),
            });
            // Read the file again so the list shows what is on now.
            state.view = None;
        }
        Err(TryRecvError::Disconnected) => {
            state.loading = false;
            state.working = false;
            state.rx = None;
            state.view = Some(Err("The check did not finish.".into()));
        }
        Err(TryRecvError::Empty) => {}
    }
}

fn state_chip(ui: &mut egui::Ui, state: &EnhancementState) {
    match state {
        EnhancementState::On => page_kit::status_chip(ui, "On", Chip::Good),
        EnhancementState::Off => page_kit::status_chip(ui, "Off", Chip::Neutral),
        EnhancementState::TurnedOffByYou => {
            page_kit::status_chip(ui, "Switched off by you", Chip::Attention)
        }
    };
}

/// Draws the panel for the selected PlayStation 2 game, or nothing.
pub(super) fn show(
    ui: &mut egui::Ui,
    state: &mut EnhancementsState,
    game_id: i64,
    path: &Path,
    title: &str,
) {
    if state.game != Some(game_id) {
        *state = EnhancementsState {
            game: Some(game_id),
            ..EnhancementsState::default()
        };
    }
    poll(state);
    if state.view.is_none() && !state.loading && state.rx.is_none() {
        state.loading = true;
        let (path, title) = (path.to_path_buf(), title.to_string());
        spawn(state, ui.ctx(), move || {
            Message::Loaded(load(&path, &title))
        });
    }
    // Nothing to offer, or still looking: nothing is drawn.
    let Some(Ok(view)) = state.view.clone() else {
        return;
    };
    if view.list.items.is_empty() {
        return;
    }

    ui.add_space(crate::ui::theme::SPACE_SM);
    egui::CollapsingHeader::new("Enhancements")
        .id_salt(("v2_enhancements", game_id))
        .default_open(false)
        .show(ui, |ui| {
            body(ui, state, &view, game_id);
        });
}

/// The same enhancements, open and in place on the game's Mods page. Here
/// the person asked for them, so looking, finding none and failing are each
/// said instead of drawing nothing.
pub(super) fn show_in_place(
    ui: &mut egui::Ui,
    state: &mut EnhancementsState,
    game_id: i64,
    path: &Path,
    title: &str,
) {
    if state.game != Some(game_id) {
        *state = EnhancementsState {
            game: Some(game_id),
            ..EnhancementsState::default()
        };
    }
    poll(state);
    if state.view.is_none() && !state.loading && state.rx.is_none() {
        state.loading = true;
        let (path, title) = (path.to_path_buf(), title.to_string());
        spawn(state, ui.ctx(), move || {
            Message::Loaded(load(&path, &title))
        });
    }
    ui.strong("Widescreen, frame rate and other enhancements");
    match state.view.clone() {
        None => {
            ui.label("Looking for the patches PCSX2 has for this exact version of the game…");
        }
        Some(Err(why)) => {
            ui.label(NOT_READ);
            ui.label(egui::RichText::new(why).weak());
        }
        Some(Ok(view)) if view.list.items.is_empty() => {
            ui.label(NONE_FOUND);
        }
        Some(Ok(view)) => body(ui, state, &view, game_id),
    }
}

const NONE_FOUND: &str = "PCSX2 has no widescreen or frame-rate patch for this exact version of the game on your computer.";
const NOT_READ: &str =
    "EmuWiz could not work out which PCSX2 patches fit this game's file, so none is offered here.";

fn body(ui: &mut egui::Ui, state: &mut EnhancementsState, view: &View, game_id: i64) {
    let list = &view.list;
    ui.label(egui::RichText::new(
        "Patches PCSX2 already has for this exact version of the game, found on your computer. Switching one on saves one line in PCSX2's settings for this game.",
    ).weak());
    match &list.confidence {
        Confidence::Exact => super::game_changes::Fit::ThisVersion.chip(ui),
        Confidence::Suggestion(why) => {
            super::game_changes::Fit::Experimental.chip(ui);
            ui.label(why);
        }
    }
    for item in &list.items {
        ui.add_space(2.0);
        ui.horizontal_wrapped(|ui| {
            let selectable = list.can_apply() && item.state == EnhancementState::Off;
            let mut on = state.selected.contains(&item.id);
            if ui
                .add_enabled(selectable, egui::Checkbox::new(&mut on, &item.title))
                .changed()
            {
                if on {
                    state.selected.insert(item.id.clone());
                } else {
                    state.selected.remove(&item.id);
                }
                state.preview = None;
            }
            state_chip(ui, &item.state);
        });
        if let Some(text) = &item.details {
            ui.add(egui::Label::new(egui::RichText::new(text).small().weak()).wrap());
        }
        if let Some(warning) = &item.warning {
            ui.add(
                egui::Label::new(
                    egui::RichText::new(warning)
                        .small()
                        .color(ui.visuals().warn_fg_color),
                )
                .wrap(),
            );
        }
    }
    for note in &list.notes {
        ui.add(
            egui::Label::new(
                egui::RichText::new(note)
                    .small()
                    .color(ui.visuals().warn_fg_color),
            )
            .wrap(),
        );
    }

    let chosen: Vec<String> = state.selected.iter().cloned().collect();
    if !chosen.is_empty() {
        ui.add_space(4.0);
        ui.label(egui::RichText::new("Preview").strong());
        match &state.preview {
            Some(Ok(preview)) => {
                for line in &preview.add {
                    let copied = preview.copied_from_global.contains(line);
                    ui.add(
                        egui::Label::new(format!(
                            "Adds  Enable = {line}{}",
                            if copied {
                                "  (already on in PCSX2's global list, kept)"
                            } else {
                                ""
                            }
                        ))
                        .wrap(),
                    );
                }
                if preview.creates_file {
                    ui.small("PCSX2 has no settings file for this game yet; one is created.");
                }
            }
            Some(Err(error)) => {
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(format!("Cannot be switched on: {error}"))
                            .color(ui.visuals().warn_fg_color),
                    )
                    .wrap(),
                );
            }
            None if state.working => {
                ui.spinner();
            }
            None => {
                let (ini, global, labels) = (
                    view.game_ini.clone(),
                    view.global_ini.clone(),
                    chosen.clone(),
                );
                state.working = true;
                spawn(state, ui.ctx(), move || {
                    Message::Previewed(patches::preview(&ini, global.as_deref(), &labels))
                });
            }
        }
    }

    let ready = matches!(state.preview, Some(Ok(_))) && !state.working;
    ui.horizontal_wrapped(|ui| {
        if ui
            .add_enabled(ready, egui::Button::new("Apply"))
            .on_hover_text("Backs up this game's PCSX2 settings file, then adds the lines above.")
            .clicked()
        {
            let (ini, global, labels) = (
                view.game_ini.clone(),
                view.global_ini.clone(),
                chosen.clone(),
            );
            state.working = true;
            spawn(state, ui.ctx(), move || {
                Message::Done(stores().and_then(|stores| {
                    patches::apply(&stores, &ini, global.as_deref(), &labels).map(|r| {
                        format!(
                            "Switched on: {}. Close PCSX2 first if it is open, then press Play.{}",
                            r.enabled.join(", "),
                            r.backup
                                .map(|b| format!(" The file as it was is kept at {}.", b.display()))
                                .unwrap_or_default()
                        )
                    })
                }))
            });
        }
        if ui
            .add_enabled(
                view.can_undo && !state.working,
                egui::Button::new("Undo last change"),
            )
            .on_hover_text(
                "Puts this game's PCSX2 settings file back as it was before the last Apply.",
            )
            .clicked()
        {
            let ini = view
                .undo_ini
                .clone()
                .unwrap_or_else(|| view.game_ini.clone());
            state.working = true;
            spawn(state, ui.ctx(), move || {
                Message::Done(stores().and_then(|stores| {
                    patches::undo(&stores, &ini).map(|report| match report {
                        Some(r) if r.restored_exactly => {
                            "Undone: the file is exactly as it was before.".to_string()
                        }
                        Some(r) => format!(
                            "Undone: removed {}. Your own later changes were kept.",
                            r.removed.join(", ")
                        ),
                        None => "Nothing to undo.".to_string(),
                    })
                }))
            });
        }
    });
    if let Some((good, text)) = &state.message {
        let colour = if *good {
            ui.visuals().text_color()
        } else {
            ui.visuals().warn_fg_color
        };
        ui.add(egui::Label::new(egui::RichText::new(text).color(colour)).wrap());
    }
    ui.collapsing("Technical details", |ui| {
        ui.push_id(("v2_enh_tech", game_id), |ui| {
            ui.add(egui::Label::new(format!("Patches read from: {}", list.source)).wrap());
            ui.add(egui::Label::new(format!("Settings file: {}", view.game_ini.display())).wrap());
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_panel_belongs_to_playstation_2_only() {
        assert!(applies_to_platform("Sony - PlayStation 2"));
        assert!(!applies_to_platform("Nintendo - GameCube"));
    }
}
