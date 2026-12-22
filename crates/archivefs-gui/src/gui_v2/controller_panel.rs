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
    self, Change, ListedPad, Mode, PadStatus, PadVerdict, pcsx2_run_state,
};
use archivefs_core::patch_manager::Pcsx2InstallationType;
use eframe::egui;

use super::ps2_style;
use crate::ui::page_kit::{self, Chip};

const MAX_DEVICE: u32 = 7;

#[derive(Debug, Clone)]
struct View {
    label: String,
    ini: PathBuf,
    /// The chosen copy's settings folder when this was read.
    dir: PathBuf,
    loaded: std::time::Instant,
    /// Files EmuWiz changed on a PCSX2 copy that is no longer the chosen one.
    other_undo: Vec<PathBuf>,
    /// The chosen copy's program when it is a plain program (not a Flatpak).
    program: Option<PathBuf>,
    text: Option<String>,
    status: PadStatus,
    can_undo: bool,
    /// `Err` is the one line saying why the streaming option is hidden.
    second_pad: Result<(), String>,
    pads: Vec<ListedPad>,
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
    second_device: Option<u32>,
    second_plan: Option<(u32, Result<Vec<Change>, String>)>,
    message: Option<(bool, String)>,
    working: bool,
    rx: Option<Receiver<Message>>,
    /// Set by the "Open Emulator Setup" button; the page drains it next frame.
    pub(super) open_setup: bool,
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

fn flatpak_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(dir) = std::env::var_os("FLATPAK_USER_DIR") {
        roots.push(PathBuf::from(dir));
    } else if let Some(home) = std::env::var_os("HOME") {
        roots.push(PathBuf::from(home).join(".local/share/flatpak"));
    }
    roots.push(PathBuf::from("/var/lib/flatpak"));
    roots
}

fn load() -> Result<View, String> {
    let found = ps2_style::installation()?;
    let data_dir = found.config_dir.clone();
    let modern = data_dir.join("inis/PCSX2.ini");
    let ini = if modern.is_file() {
        modern
    } else {
        data_dir.join("PCSX2.ini")
    };
    let text = match std::fs::read_to_string(&ini) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => {
            return Err(
                "EmuWiz couldn't read PCSX2's settings file, so it offers no changes here.".into(),
            );
        }
    };
    let status = controller::analyze(text.as_deref())?;
    Ok(View {
        second_pad: controller::second_pad_availability(controller::installation_version(
            &found,
            &flatpak_roots(),
        )),
        pads: controller::listed_pads(),
        can_undo: controller::can_undo(&stores()?, &ini),
        label: found.label(),
        dir: found.config_dir.clone(),
        loaded: std::time::Instant::now(),
        other_undo: controller::undoable_files(&stores()?)
            .into_iter()
            .filter(|p| *p != ini)
            .collect(),
        program: (found.installation_type != Pcsx2InstallationType::FlatpakUser
            && found.installation_type != Pcsx2InstallationType::FlatpakSystem)
            .then(|| found.executable.clone()),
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
            state.second_plan = None;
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
    // Read again now and then: the player may have chosen another PCSX2 in
    // Emulator Setup and come back to this same game.
    if let Some(Ok(view)) = &state.view {
        const REREAD: std::time::Duration = std::time::Duration::from_secs(5);
        if state.rx.is_none() && !state.working && view.loaded.elapsed() >= REREAD {
            state.loading = true;
            spawn(state, ui.ctx(), || Message::Loaded(load()));
        } else {
            ui.ctx().request_repaint_after(REREAD);
        }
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
                if ui.button("Open Emulator Setup").clicked() {
                    state.open_setup = true;
                }
            }
            Some(Ok(view)) => body(ui, state, &view),
        });
}

fn body(ui: &mut egui::Ui, state: &mut ControllerState, view: &View) {
    ui.add(
        egui::Label::new(
            egui::RichText::new(format!(
                "These are {}'s controller settings for player 1. They are shared by every PlayStation 2 game on it.",
                view.label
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
    } else {
        if view.status.verdict != PadVerdict::Controller {
            offer(ui, state, view);
        }
        streaming(ui, state, view);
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
            let dir = view.dir.clone();
            let program = view.program.clone();
            spawn(state, ui.ctx(), move || {
                Message::Done(same_copy(&dir).and_then(|()| run_undo(&ini, program.as_deref())))
            });
        }
    }
    for earlier in &view.other_undo {
        ui.add_space(4.0);
        if ui
            .add_enabled(
                !state.working,
                egui::Button::new("Undo on the PCSX2 you used before"),
            )
            .on_hover_text(earlier.display().to_string())
            .clicked()
        {
            state.working = true;
            let ini = earlier.clone();
            spawn(state, ui.ctx(), move || Message::Done(run_undo(&ini, None)));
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
                        if mode == Mode::ReplaceKeyboard {
                            "Keyboard buttons shown above are replaced; buttons already on a controller are kept. Deadzone, sensitivity and rumble strength are not touched. PCSX2 must be closed."
                        } else {
                            "Buttons you have already set are kept. Deadzone, sensitivity and rumble strength are not touched. PCSX2 must be closed."
                        },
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
                let program = view.program.clone();
                let dir = view.dir.clone();
                spawn(state, ui.ctx(), move || {
                    Message::Done(run_apply(&ini, &dir, program.as_deref(), &changes))
                });
            }
        }
    }
}

/// The PCSX2 Play starts must still be the copy the panel showed: the player
/// may have chosen another one in Emulator Setup since. Looked up again on the
/// worker, right before anything is written.
fn same_copy(shown: &std::path::Path) -> Result<(), String> {
    let now = ps2_style::installation()?;
    if now.config_dir == shown {
        Ok(())
    } else {
        Err("You chose a different PCSX2 in Emulator Setup. EmuWiz has reloaded this page; check it and try again.".into())
    }
}

fn run_apply(
    ini: &std::path::Path,
    dir: &std::path::Path,
    program: Option<&std::path::Path>,
    changes: &[Change],
) -> Result<String, String> {
    same_copy(dir)?;
    let report = controller::apply(&stores()?, ini, changes, &|| pcsx2_run_state(program))?;
    Ok(format!(
        "Done: {} setting(s) added. A backup is kept, and you can Undo.",
        report.written
    ))
}

fn run_undo(ini: &std::path::Path, program: Option<&std::path::Path>) -> Result<String, String> {
    match controller::undo(&stores()?, ini, &|| pcsx2_run_state(program))? {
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

/// "Also work while streaming": the same layout for a second controller
/// number, added as extra lines. Available even when the pad is already set up.
fn streaming(ui: &mut egui::Ui, state: &mut ControllerState, view: &View) {
    if view.status.pad_type.as_deref() != Some("DualShock2") {
        return;
    }
    if let Err(why) = &view.second_pad {
        ui.add_space(6.0);
        ui.add(egui::Label::new(egui::RichText::new(why).small().weak()).wrap());
        return;
    }
    ui.add_space(6.0);
    egui::CollapsingHeader::new("Also work while streaming")
        .id_salt("v2_pcsx2_controller_second")
        .default_open(false)
        .show(ui, |ui| {
            ui.add(
                egui::Label::new(
                    egui::RichText::new(
                        "Adds the same buttons for a second controller number, so this layout also works when a stream's controller or a second pad connects. Nothing you have set is changed.",
                    )
                    .weak(),
                )
                .wrap(),
            );
            let suggested = controller::suggest_second_device(&view.status);
            let device = state.second_device.get_or_insert(suggested);
            let mut d = *device;
            ui.horizontal(|ui| {
                ui.label("Controller number to add");
                ui.add(egui::DragValue::new(&mut d).range(0..=MAX_DEVICE));
            });
            if d != *device {
                *device = d;
                state.second_plan = None;
            }
            let device = *device;
            if view.pads.is_empty() {
                ui.label(
                    egui::RichText::new(
                        "EmuWiz doesn't see a game controller right now. Connect one (or start your stream), then reopen this page.",
                    )
                    .small(),
                );
            }
            for pad in &view.pads {
                let kind = if pad.virtual_pad {
                    "streaming or software pad"
                } else {
                    "pad"
                };
                ui.label(
                    egui::RichText::new(format!("The system lists: {} ({kind})", pad.name)).small(),
                );
            }
            ui.add(
                egui::Label::new(
                    egui::RichText::new(
                        "PCSX2 gives each controller a number in the order it sees them, and frees the number when it disconnects. EmuWiz can't tell which number a stream's controller will get.",
                    )
                    .small()
                    .weak(),
                )
                .wrap(),
            );
            ui.add(
                egui::Label::new(
                    egui::RichText::new(
                        "A second controller will also control player 1, so this isn't for two-player games on one screen.",
                    )
                    .small()
                    .color(ui.visuals().warn_fg_color),
                )
                .wrap(),
            );
            if state.second_plan.as_ref().is_none_or(|(d, _)| *d != device) {
                state.second_plan = Some((
                    device,
                    controller::plan_second_pad(view.text.as_deref().unwrap_or_default(), device),
                ));
            }
            let Some((_, plan)) = state.second_plan.clone() else {
                return;
            };
            match plan {
                Err(reason) => {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(reason).color(ui.visuals().warn_fg_color),
                        )
                        .wrap(),
                    );
                }
                Ok(changes) if changes.is_empty() => {
                    ui.label(format!("Controller number {device} is already added for every button."));
                }
                Ok(changes) => {
                    ui.label(egui::RichText::new("Preview").strong());
                    ui.label(format!(
                        "Adds {} lines to player 1, including both sticks, the triggers, the analog button and rumble. Existing lines stay.",
                        changes.len()
                    ));
                    egui::CollapsingHeader::new("Show every line")
                        .id_salt("v2_pcsx2_controller_second_lines")
                        .show(ui, |ui| {
                            for line in controller::preview_lines(&changes) {
                                ui.label(egui::RichText::new(line).small());
                            }
                        });
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(
                                "With two numbers, a game's rumble goes to both controllers when both are connected. PCSX2 must be closed.",
                            )
                            .small()
                            .weak(),
                        )
                        .wrap(),
                    );
                    if ui
                        .add_enabled(!state.working, egui::Button::new("Also work while streaming"))
                        .clicked()
                    {
                        state.working = true;
                        let ini = view.ini.clone();
                        let program = view.program.clone();
                        let dir = view.dir.clone();
                        spawn(state, ui.ctx(), move || {
                            Message::Done(run_apply(&ini, &dir, program.as_deref(), &changes))
                        });
                    }
                }
            }
            ui.add(
                egui::Label::new(
                    egui::RichText::new(
                        "Steps: start the stream before you start the game. If the controller doesn't respond, press Undo and add the other number.",
                    )
                    .small(),
                )
                .wrap(),
            );
        });
}
