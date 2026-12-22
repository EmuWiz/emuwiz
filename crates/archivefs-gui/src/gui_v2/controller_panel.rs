//! The Controller panel for one PlayStation 2 game: which controller PCSX2 is
//! set up for, which buttons are mapped, and a known-good game-controller
//! mapping with Preview, Apply and Undo.
//!
//! The pad settings are PCSX2's own and shared by every PS2 game on that
//! installation, and the panel says so before Apply. Files are read and
//! written on a worker thread, never while drawing. EmuWiz does not open
//! input devices, so it names the controller number it would use and says
//! it cannot tell which physical pad that is.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};

use archivefs_core::apollo::pcsx2::Pcsx2Stores;
use archivefs_core::apollo::pcsx2::controller::{
    self, Change, Mode, PadStatus, PadVerdict, pcsx2_run_state,
};
use eframe::egui;

use super::ps2_style;
use crate::ui::page_kit::{self, Chip};

const MAX_DEVICE: u32 = 7;

#[derive(Debug, Clone)]
struct View {
    executable: PathBuf,
    data_dir: PathBuf,
    ini: PathBuf,
    text: Option<String>,
    status: PadStatus,
    can_undo: bool,
}

enum Message {
    Loaded(Result<View, String>),
    Done(Result<String, String>),
}

#[derive(Default)]
pub(super) struct ControllerState {
    game: Option<i64>,
    view: Option<Result<View, String>>,
    loading: bool,
    device: Option<u32>,
    replace_keyboard: bool,
    plan: Option<(u32, Mode, Result<Vec<Change>, String>)>,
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

fn load() -> Result<View, String> {
    let (executable, data_dir) = ps2_style::installation()?;
    let modern = data_dir.join("inis/PCSX2.ini");
    let ini = if modern.is_file() {
        modern
    } else {
        data_dir.join("PCSX2.ini")
    };
    let text = std::fs::read_to_string(&ini).ok();
    let status = controller::analyze(text.as_deref())?;
    Ok(View {
        can_undo: controller::can_undo(&stores()?, &ini),
        executable,
        data_dir,
        ini,
        text,
        status,
    })
}

fn spawn(
    state: &mut ControllerState,
    ctx: &egui::Context,
    job: impl FnOnce() -> Message + Send + 'static,
) {
    let (tx, rx) = mpsc::channel();
    let ctx = ctx.clone();
    std::thread::Builder::new()
        .name("apollo-controller".into())
        .spawn(move || {
            let _ = tx.send(job());
            ctx.request_repaint();
        })
        .ok();
    state.rx = Some(rx);
}

fn poll(state: &mut ControllerState) {
    let Some(rx) = &state.rx else { return };
    match rx.try_recv() {
        Ok(Message::Loaded(view)) => {
            state.loading = false;
            state.view = Some(view);
            state.rx = None;
        }
        Ok(Message::Done(result)) => {
            state.working = false;
            state.rx = None;
            state.plan = None;
            state.message = Some(match result {
                Ok(text) => (true, text),
                Err(text) => (false, text),
            });
            // Read the file again so the panel shows what is set now.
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

fn installation_name(view: &View) -> String {
    let exe = view.executable.to_string_lossy();
    if view
        .data_dir
        .to_string_lossy()
        .contains(".var/app/net.pcsx2.PCSX2")
    {
        "PCSX2 (Flatpak)".into()
    } else if view.data_dir.join("portable.ini").is_file() {
        format!("portable PCSX2 in {}", view.data_dir.display())
    } else {
        format!("PCSX2 at {exe}")
    }
}

fn headline(status: &PadStatus) -> (String, Chip) {
    let devices = |d: &[u32]| {
        d.iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(" and ")
    };
    match status.verdict {
        PadVerdict::Controller => (
            format!(
                "Set up for a game controller (controller number {}).",
                devices(&status.devices)
            ),
            Chip::Good,
        ),
        PadVerdict::Keyboard => ("Set up for the keyboard only.".into(), Chip::Attention),
        PadVerdict::NotSetUp => (
            "No controller is set up for player 1.".into(),
            Chip::Attention,
        ),
        PadVerdict::Partial => (
            format!(
                "{} of {} buttons are mapped.",
                status.mapped_essential(),
                status.total_essential()
            ),
            Chip::Attention,
        ),
    }
}

/// Draws the panel for the selected PlayStation 2 game, or nothing.
pub(super) fn show(ui: &mut egui::Ui, state: &mut ControllerState, game_id: i64) {
    if state.game != Some(game_id) {
        *state = ControllerState {
            game: Some(game_id),
            ..ControllerState::default()
        };
    }
    poll(state);
    if state.view.is_none() && !state.loading && state.rx.is_none() {
        state.loading = true;
        spawn(state, ui.ctx(), || Message::Loaded(load()));
    }
    ui.add_space(crate::ui::theme::SPACE_SM);
    egui::CollapsingHeader::new("Controller")
        .id_salt(("v2_pcsx2_controller", game_id))
        .default_open(false)
        .show(ui, |ui| match state.view.clone() {
            None => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Checking your PCSX2 controller settings…");
                });
            }
            Some(Err(reason)) => {
                ui.add(egui::Label::new(egui::RichText::new(reason).weak()).wrap());
            }
            Some(Ok(view)) => body(ui, state, &view),
        });
}

fn body(ui: &mut egui::Ui, state: &mut ControllerState, view: &View) {
    ui.add(
        egui::Label::new(
            egui::RichText::new(format!(
                "These are {}'s controller settings for player 1. They are shared by every PlayStation 2 game on it.",
                installation_name(view)
            ))
            .weak(),
        )
        .wrap(),
    );
    let (text, chip) = headline(&view.status);
    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new(text).strong());
        page_kit::status_chip(
            ui,
            match view.status.verdict {
                PadVerdict::Controller => "Already set up",
                _ => "Needs setup",
            },
            chip,
        );
    });
    let missing = view.status.missing();
    if !missing.is_empty() && view.status.verdict == PadVerdict::Partial {
        ui.add(
            egui::Label::new(
                egui::RichText::new(format!("Not mapped: {}", missing.join(", "))).small(),
            )
            .wrap(),
        );
    }
    egui::CollapsingHeader::new("Show every button")
        .id_salt("v2_pcsx2_controller_rows")
        .show(ui, |ui| {
            for row in &view.status.rows {
                let value = if row.bindings.is_empty() {
                    "not mapped".to_string()
                } else {
                    row.bindings.join(", ")
                };
                ui.label(egui::RichText::new(format!("{}: {value}", row.label)).small());
            }
        });

    if view.text.is_none() {
        // PCSX2 has not run yet: its own first-run setup must come first, so
        // EmuWiz does not create a partial settings file.
        ui.add(
            egui::Label::new(
                egui::RichText::new(
                    "PCSX2 hasn't created its settings yet. Start PCSX2 once and finish its first-run setup, then come back here.",
                )
                .color(ui.visuals().warn_fg_color),
            )
            .wrap(),
        );
    } else if view.status.verdict != PadVerdict::Controller {
        offer(ui, state, view);
    }
    if let Some((ok, text)) = &state.message {
        ui.add_space(4.0);
        let color = if *ok {
            ui.visuals().text_color()
        } else {
            ui.visuals().warn_fg_color
        };
        ui.add(egui::Label::new(egui::RichText::new(text).color(color)).wrap());
    }
    if view.can_undo {
        ui.add_space(4.0);
        if ui
            .add_enabled(!state.working, egui::Button::new("Undo controller setup"))
            .clicked()
        {
            state.working = true;
            let ini = view.ini.clone();
            spawn(state, ui.ctx(), move || Message::Done(run_undo(&ini)));
        }
    }
    ui.add(
        egui::Label::new(
            egui::RichText::new(
                "EmuWiz can't press your buttons. After applying, start a game and try them yourself.",
            )
            .small()
            .weak(),
        )
        .wrap(),
    );
}

fn offer(ui: &mut egui::Ui, state: &mut ControllerState, view: &View) {
    let device = state
        .device
        .get_or_insert_with(|| view.status.devices.first().copied().unwrap_or(0));
    let mut d = *device;
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.label("Use controller number");
        ui.add(egui::DragValue::new(&mut d).range(0..=MAX_DEVICE));
    });
    if d != *device {
        *device = d;
        state.plan = None;
    }
    ui.add(
        egui::Label::new(
            egui::RichText::new(
                "PCSX2 counts game controllers from 0 in the order the system lists them. EmuWiz doesn't open input devices, so it can't tell which pad is number 0. If the wrong pad responds, Undo and try another number.",
            )
            .small()
            .weak(),
        )
        .wrap(),
    );
    let device = *device;
    let has_keyboard = view.status.rows.iter().any(|r| {
        r.bindings
            .iter()
            .any(|b| b.starts_with("Keyboard/") || b.starts_with("Pointer-"))
    });
    let before = state.replace_keyboard;
    if has_keyboard {
        ui.checkbox(
            &mut state.replace_keyboard,
            "Also replace my keyboard buttons with the controller",
        );
    } else {
        state.replace_keyboard = false;
    }
    if before != state.replace_keyboard {
        state.plan = None;
    }
    let mode = if state.replace_keyboard {
        Mode::ReplaceKeyboard
    } else {
        Mode::FillMissing
    };
    if state
        .plan
        .as_ref()
        .is_none_or(|(d, m, _)| *d != device || *m != mode)
    {
        state.plan = Some((
            device,
            mode,
            controller::plan(view.text.as_deref().unwrap_or_default(), device, mode),
        ));
    }
    let Some((_, _, plan)) = state.plan.clone() else {
        return;
    };
    ui.label(egui::RichText::new("Preview").strong());
    match plan {
        Err(reason) => {
            ui.add(
                egui::Label::new(
                    egui::RichText::new(format!("Can't be set up: {reason}"))
                        .color(ui.visuals().warn_fg_color),
                )
                .wrap(),
            );
        }
        Ok(changes) if changes.is_empty() => {
            ui.label("Nothing to add: every button already has a binding.");
        }
        Ok(changes) => {
            for line in controller::preview_lines(&changes) {
                ui.add(egui::Label::new(egui::RichText::new(line).small()).wrap());
            }
            ui.add(
                egui::Label::new(
                    egui::RichText::new(
                        "Buttons you have already set are kept. Deadzone, sensitivity and rumble strength are not touched. PCSX2 must be closed.",
                    )
                    .small()
                    .weak(),
                )
                .wrap(),
            );
            if ui
                .add_enabled(!state.working, egui::Button::new("Apply to all PS2 games"))
                .clicked()
            {
                state.working = true;
                let ini = view.ini.clone();
                spawn(state, ui.ctx(), move || {
                    Message::Done(run_apply(&ini, &changes))
                });
            }
        }
    }
}

fn run_apply(ini: &std::path::Path, changes: &[Change]) -> Result<String, String> {
    let report = controller::apply(&stores()?, ini, changes, &pcsx2_run_state)?;
    Ok(format!(
        "Done: {} setting(s) added. A backup is kept, and you can Undo.",
        report.written
    ))
}

fn run_undo(ini: &std::path::Path) -> Result<String, String> {
    match controller::undo(&stores()?, ini, &pcsx2_run_state)? {
        None => Ok("Nothing to undo.".into()),
        Some(r) if r.restored_exactly => {
            Ok("Undone: PCSX2's settings are exactly as they were.".into())
        }
        Some(r) if r.left.is_empty() => Ok(format!(
            "Undone: {} setting(s) taken back. Everything else was kept.",
            r.restored.len()
        )),
        Some(r) => Ok(format!(
            "Undone: {} setting(s) taken back. Left as you have them now: {}.",
            r.restored.len(),
            r.left.join(", ")
        )),
    }
}
