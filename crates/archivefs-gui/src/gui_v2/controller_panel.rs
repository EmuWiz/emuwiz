//! The Controller panel for one PlayStation 1 or 2 game: which controller
//! PCSX2 or DuckStation is set up for, which buttons are mapped, and a
//! known-good game-controller mapping with Preview, Apply and Undo.
//!
//! The pad settings are the emulator's own and shared by every game on that
//! installation, and the panel says so before Apply. Files are read and
//! written on a worker thread, never while drawing. EmuWiz does not open
//! input devices, so it names the controller number it would use and says
//! it cannot tell which physical pad that is.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};

use archivefs_core::apollo::duckstation;
use archivefs_core::apollo::pcsx2::Pcsx2Stores;
use archivefs_core::apollo::pcsx2::controller::{
    self, Change, ListedPad, Mode, PadSpec, PadStatus, PadVerdict, pcsx2_run_state,
};
use archivefs_core::patch_manager::Pcsx2InstallationType;
use eframe::egui;

use super::ps2_style;
use crate::ui::page_kit::{self, Chip};

const MAX_DEVICE: u32 = 7;

/// Which emulator's pad the panel shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Target {
    #[default]
    Pcsx2,
    DuckStation,
}

impl Target {
    fn name(self) -> &'static str {
        match self {
            Target::Pcsx2 => "PCSX2",
            Target::DuckStation => "DuckStation",
        }
    }
    fn console(self) -> &'static str {
        match self {
            Target::Pcsx2 => "PS2",
            Target::DuckStation => "PS1",
        }
    }
    fn journal(self) -> &'static str {
        match self {
            Target::Pcsx2 => "pcsx2-style-journal.json",
            Target::DuckStation => "duckstation-controller-store.json",
        }
    }
    fn backups(self) -> &'static str {
        match self {
            Target::Pcsx2 => "pcsx2-settings-backups",
            Target::DuckStation => "duckstation-settings-backups",
        }
    }
    fn run_state(self, program: Option<&std::path::Path>) -> controller::RunState {
        match self {
            Target::Pcsx2 => pcsx2_run_state(program),
            Target::DuckStation => duckstation::duckstation_run_state(program),
        }
    }
}

#[derive(Debug, Clone)]
struct View {
    target: Target,
    label: String,
    /// Why a chosen profile or a game's own settings may replace these.
    overrides: Option<duckstation::Overrides>,
    ini: PathBuf,
    /// The chosen copy's settings folder when this was read.
    dir: PathBuf,
    /// Files EmuWiz changed on a copy that is no longer the chosen one.
    other_undo: Vec<controller::Undoable>,
    /// The chosen copy's program when it is a plain program (not a Flatpak).
    program: Option<PathBuf>,
    text: Option<String>,
    status: PadStatus,
    can_undo: bool,
    /// `Err` is the one line saying why the streaming option is hidden.
    second_pad: Result<(), String>,
    pads: Vec<ListedPad>,
}

/// What a read found: the view, or why there is none, and the changes EmuWiz
/// made earlier that Undo can still reach either way.
struct Loaded {
    view: Result<View, String>,
    earlier: Vec<controller::Undoable>,
}

enum Message {
    Loaded(Box<Loaded>),
    Done(Result<String, String>),
}

#[derive(Default)]
pub(super) struct ControllerState {
    game: Option<i64>,
    target: Target,
    view: Option<Result<View, String>>,
    /// Changes still undoable from the journal, shown even when there is no
    /// view (the chosen copy can't be found).
    earlier: Vec<controller::Undoable>,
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
    loaded_at: Option<std::time::Instant>,
}

impl ControllerState {
    /// A read or a change is under way: nothing else may start.
    fn busy(&self) -> bool {
        self.working || self.loading
    }
}

const REREAD: std::time::Duration = std::time::Duration::from_secs(5);

/// Whether to read the settings now: only while the section is open, once
/// at a time, the first time and then every few seconds (the player may have
/// chosen another PCSX2 in Emulator Setup and come back to this same game).
fn load_due(state: &ControllerState, open: bool, now: std::time::Instant) -> bool {
    open && state.rx.is_none()
        && !state.busy()
        && (state.view.is_none()
            || state
                .loaded_at
                .is_none_or(|t| now.duration_since(t) >= REREAD))
}

/// The emulator whose pad the panel shows for a game on `platform`.
pub(super) fn target_for_platform(platform: &str) -> Option<Target> {
    if ps2_style::applies_to_platform(platform) {
        return Some(Target::Pcsx2);
    }
    let p = platform.to_ascii_lowercase();
    let other_sony = [
        "playstation 2",
        "playstation 3",
        "playstation 4",
        "playstation 5",
    ]
    .iter()
    .any(|n| p.contains(n))
        || p.contains("portable")
        || p.contains("vita")
        || p.contains("psp")
        || p.contains("ps2");
    ((p.contains("playstation") && !other_sony) || p == "ps1" || p == "psx")
        .then_some(Target::DuckStation)
}

/// Whether the panel is for this game at all: only when Play starts the game
/// in this emulator. Otherwise its settings would change nothing for the game.
pub(super) enum Gate {
    Show,
    /// One plain line instead of the panel.
    Say(String),
}

pub(super) fn gate(target: Target, source: &super::native_workflows::PlaySource) -> Gate {
    use super::native_workflows::PlaySource;
    use archivefs_core::launch::LaunchTarget;
    let own = match target {
        Target::Pcsx2 => "pcsx2",
        Target::DuckStation => "duckstation",
    };
    match source {
        PlaySource::Waiting => Gate::Say(
            "EmuWiz is still checking which emulator Play starts this game in.".into(),
        ),
        PlaySource::WillAsk => Gate::Say(
            "More than one way to play this game is set up and none is chosen, so EmuWiz offers no controller changes yet. Choose one in Emulator Setup.".into(),
        ),
        PlaySource::NotCovered => Gate::Say(
            "EmuWiz can't tell which emulator Play starts this game in, so it offers no controller changes.".into(),
        ),
        PlaySource::Card { headline, .. } => Gate::Say(format!(
            "Play can't start this game right now ({}), so EmuWiz offers no controller changes.",
            headline.trim_end_matches('.')
        )),
        PlaySource::Candidate { candidate, .. } => match &candidate.target {
            LaunchTarget::Standalone { adapter_id, .. } if *adapter_id == own => Gate::Show,
            LaunchTarget::Standalone { adapter_id, .. } => Gate::Say(format!(
                "This game plays in {}, which has its own controller settings.",
                match *adapter_id {
                    "pcsx2" => "PCSX2",
                    "duckstation" => "DuckStation",
                    other => other,
                }
            )),
            LaunchTarget::RetroArchCore { .. } => Gate::Say(
                "This game plays in RetroArch, which has its own controller settings.".into(),
            ),
        },
    }
}

impl View {
    /// The pad table for what the file holds now.
    fn spec(&self) -> &'static PadSpec {
        match self.target {
            Target::Pcsx2 => &controller::PCSX2,
            Target::DuckStation => duckstation::spec_for(self.text.as_deref().unwrap_or_default()),
        }
    }
}

fn stores(target: Target) -> Result<Pcsx2Stores, String> {
    Ok(Pcsx2Stores {
        journal: archivefs_core::app_dirs::data_path(target.journal())
            .map_err(|e| e.to_string())?,
        backups: archivefs_core::app_dirs::data_path(target.backups())
            .map_err(|e| e.to_string())?,
    })
}

pub(super) fn flatpak_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(dir) = std::env::var_os("FLATPAK_USER_DIR") {
        roots.push(PathBuf::from(dir));
    } else if let Some(home) = std::env::var_os("HOME") {
        roots.push(PathBuf::from(home).join(".local/share/flatpak"));
    }
    roots.push(PathBuf::from("/var/lib/flatpak"));
    roots
}

fn load(target: Target) -> Result<View, String> {
    if target == Target::DuckStation {
        return load_duckstation();
    }
    let found = ps2_style::installation()?;
    let data_dir = found.config_dir.clone();
    let modern = data_dir.join("inis/PCSX2.ini");
    let ini = if modern.is_file() {
        modern
    } else {
        data_dir.join("PCSX2.ini")
    };
    let text = read_settings(Target::Pcsx2, &ini)?;
    let status = controller::analyze(text.as_deref())?;
    Ok(View {
        target: Target::Pcsx2,
        overrides: None,
        second_pad: controller::second_pad_availability(controller::installation_version(
            &found,
            &flatpak_roots(),
        )),
        pads: controller::listed_pads(),
        can_undo: controller::can_undo(&stores(Target::Pcsx2)?, &ini),
        label: found.label(),
        dir: found.config_dir.clone(),
        other_undo: controller::undoable_files(&stores(Target::Pcsx2)?)
            .into_iter()
            .filter(|u| u.ini != ini)
            .collect(),
        program: program_of(&found),
        ini,
        text,
        status,
    })
}

/// The settings file's text; `None` when the emulator has not made one yet.
fn read_settings(target: Target, ini: &std::path::Path) -> Result<Option<String>, String> {
    let name = target.name();
    if std::fs::symlink_metadata(ini).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(format!(
            "{name}'s settings file is a link to another file. EmuWiz never changes a file through a link, so it offers no changes here; set the controller in {name}'s own Controller settings."
        ));
    }
    match std::fs::read_to_string(ini) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(format!(
            "EmuWiz couldn't read {name}'s settings file, so it offers no changes here."
        )),
    }
}

/// DuckStation: the folder comes only from the shared answer about the copy
/// Play starts.
fn load_duckstation() -> Result<View, String> {
    let spec_target = Target::DuckStation;
    let found = duckstation::installation::play_installation()?;
    let ini = found.settings_file();
    let text = read_settings(spec_target, &ini)?;
    let spec = duckstation::spec_for(text.as_deref().unwrap_or_default());
    let status = controller::analyze_for(spec, text.as_deref())?;
    let store = stores(spec_target)?;
    let overrides = duckstation::overrides(
        text.as_deref().unwrap_or_default(),
        Some(&found.game_settings_dir()),
    );
    Ok(View {
        target: spec_target,
        overrides: overrides.any().then_some(overrides),
        second_pad: Ok(()),
        pads: controller::listed_pads(),
        can_undo: controller::can_undo_for(spec, &store, &ini),
        label: found.label.clone(),
        dir: found.config_dir.clone(),
        other_undo: controller::undoable_files_for(spec, &store)
            .into_iter()
            .filter(|u| u.ini != ini)
            .collect(),
        program: found.program.clone(),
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
            state.view = Some(view.view);
            state.earlier = view.earlier;
            state.rx = None;
            state.loaded_at = Some(std::time::Instant::now());
            // The copy, or the file, may have changed: never keep a preview
            // made from the old one.
            state.plan = None;
            state.second_plan = None;
        }
        Ok(Message::Done(result)) => {
            state.working = false;
            state.loading = false;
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

/// The chip beside the headline, for both emulators: "Ready" once every
/// button has a controller binding, whatever keyboard lines remain.
fn chip_label(status: &PadStatus) -> &'static str {
    match status.verdict {
        PadVerdict::Controller => "Ready",
        _ => "Needs setup",
    }
}

/// The chip text: "Ready" is only said when nothing replaces this pad for the
/// game; a chosen profile is named, and games with their own setup are said.
fn chip_text(status: &PadStatus, overrides: Option<&duckstation::Overrides>) -> String {
    let base = chip_label(status);
    match overrides {
        Some(o) if base == "Ready" => match &o.profile {
            Some(name) => format!("Uses profile {name}"),
            None if o.couldnt_check && o.games == 0 => {
                "Some games' settings couldn't be read".to_string()
            }
            None => "Some games differ".to_string(),
        },
        _ => base.to_string(),
    }
}

/// The quiet second line when keyboard lines are still there beside the
/// controller ones.
fn keyboard_note(status: &PadStatus) -> Option<&'static str> {
    status
        .keyboard_kept
        .then_some("Your keyboard buttons are kept too.")
}

/// Buttons whose bindings are all keyboard or mouse ones (a combination with a
/// controller part, like `Keyboard/Shift & SDL-0/A`, counts as a controller).
fn keyboard_only_rows(status: &PadStatus) -> impl Iterator<Item = &controller::PadRow> {
    status
        .rows
        .iter()
        .filter(|r| r.essential && !r.bindings.is_empty())
        .filter(|r| {
            r.bindings
                .iter()
                .all(|b| controller::kind_of(b) == controller::BindingKind::Keyboard)
        })
}

fn keyboard_only_labels(status: &PadStatus) -> Vec<&'static str> {
    keyboard_only_rows(status).map(|r| r.label).collect()
}

/// Buttons with a binding of a kind EmuWiz doesn't recognise and no controller
/// one: left alone, and said.
fn unrecognised_labels(status: &PadStatus) -> Vec<&'static str> {
    status
        .rows
        .iter()
        .filter(|r| r.essential && !r.bindings.is_empty())
        .filter(|r| {
            let kinds: Vec<_> = r.bindings.iter().map(|b| controller::kind_of(b)).collect();
            !kinds.contains(&controller::BindingKind::Controller)
                && !kinds
                    .iter()
                    .all(|k| *k == controller::BindingKind::Keyboard)
        })
        .map(|r| r.label)
        .collect()
}

/// "N of M buttons are mapped" while some have no binding; once every button
/// has one, say how many still use only the keyboard instead.
fn partial_headline(status: &PadStatus) -> String {
    let total = status.total_essential();
    let mapped = status.mapped_essential();
    if mapped < total {
        if keyboard_only_labels(status).len() == mapped && mapped > 0 {
            return format!(
                "{mapped} of {total} buttons are set, all on the {}.",
                keyboard_word(status)
            );
        }
        return format!("{mapped} of {total} buttons are mapped.");
    }
    let keyboard_only = keyboard_only_labels(status).len();
    format!(
        "{} of {total} buttons use a game controller; {} only the {}.",
        total - keyboard_only,
        if keyboard_only == 1 {
            "1 still uses".to_string()
        } else {
            format!("{keyboard_only} still use")
        },
        keyboard_word(status)
    )
}

/// "keyboard", or "keyboard or mouse" when a mouse binding is on one of the
/// buttons that are counted as keyboard-only. A mouse line on a button that
/// also has a controller binding does not change what the others use.
fn keyboard_word(status: &PadStatus) -> &'static str {
    let mouse =
        keyboard_only_rows(status).any(|r| r.bindings.iter().any(|b| b.starts_with("Pointer-")));
    if mouse {
        "keyboard or mouse"
    } else {
        "keyboard"
    }
}

fn headline(status: &PadStatus) -> (String, Chip) {
    if let Some(other) = status
        .pad_type
        .as_deref()
        .filter(|_| status.verdict == PadVerdict::Partial && status.other_pad_type)
    {
        return (
            format!("Player 1 is set to \"{other}\", not the standard controller."),
            Chip::Attention,
        );
    }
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
        PadVerdict::Partial => (partial_headline(status), Chip::Attention),
    }
}

/// Draws the panel for the selected PlayStation game, or nothing.
pub(super) fn show(ui: &mut egui::Ui, state: &mut ControllerState, game_id: i64, target: Target) {
    show_with_note(ui, state, game_id, target, None);
}

/// [`show`] for a game whose emulator cannot be used for controller changes
/// right now (`note` says why): the reason is given in the section, and an
/// earlier change from the journal can still be undone from here.
pub(super) fn show_unavailable(
    ui: &mut egui::Ui,
    state: &mut ControllerState,
    game_id: i64,
    target: Target,
    note: &str,
) {
    show_with_note(ui, state, game_id, target, Some(note));
}

fn show_with_note(
    ui: &mut egui::Ui,
    state: &mut ControllerState,
    game_id: i64,
    target: Target,
    note: Option<&str>,
) {
    if state.game != Some(game_id) || state.target != target {
        *state = ControllerState {
            game: Some(game_id),
            target,
            ..ControllerState::default()
        };
    }
    poll(state);
    if note.is_some() && state.view.is_some() && state.earlier.is_empty() && state.message.is_none()
    {
        // Nothing to undo and nothing to change: the caller's line says why.
        return;
    }
    ui.add_space(crate::ui::theme::SPACE_SM);
    let header = egui::CollapsingHeader::new("Controller")
        .id_salt(("v2_pcsx2_controller", game_id, target.name()))
        .default_open(false)
        .show(ui, |ui| match state.view.clone() {
            _ if note.is_some() && state.view.is_some() => {
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(
                            "Changes EmuWiz made earlier can still be undone, even though controller changes are not offered now.",
                        )
                        .weak(),
                    )
                    .wrap(),
                );
                let earlier = state.earlier.clone();
                undo_earlier(ui, state, target, spec_of(target), &earlier);
                message_line(ui, &state.message);
            }
            None => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(format!(
                        "Checking your {} controller settings…",
                        target.name()
                    ));
                });
            }
            Some(Err(reason)) => {
                ui.add(egui::Label::new(egui::RichText::new(reason).weak()).wrap());
                if ui.button("Open Emulator Setup").clicked() {
                    state.open_setup = true;
                }
                // The journal's own record: an earlier change can be undone
                // even when no copy is chosen now.
                let earlier = state.earlier.clone();
                undo_earlier(ui, state, target, spec_of(target), &earlier);
                message_line(ui, &state.message);
            }
            Some(Ok(view)) => body(ui, state, &view),
        });
    let open = header.body_returned.is_some();
    if load_due(state, open, std::time::Instant::now()) {
        state.loading = true;
        spawn(state, ui.ctx(), move || {
            Message::Loaded(Box::new(Loaded {
                view: load(target),
                earlier: earlier_undo(target),
            }))
        });
    } else if open {
        ui.ctx().request_repaint_after(REREAD);
    }
}

/// What the last Apply or Undo said, wherever the section is drawn.
fn message_line(ui: &mut egui::Ui, message: &Option<(bool, String)>) {
    if let Some((ok, text)) = message {
        ui.add_space(4.0);
        let color = if *ok {
            ui.visuals().text_color()
        } else {
            ui.visuals().warn_fg_color
        };
        ui.add(egui::Label::new(egui::RichText::new(text).color(color)).wrap());
    }
}

fn body(ui: &mut egui::Ui, state: &mut ControllerState, view: &View) {
    ui.add(
        egui::Label::new(
            egui::RichText::new(format!(
                "{}'s controller settings for player 1, shared by all PlayStation {} games on it.",
                view.target.name(),
                if view.target == Target::Pcsx2 {
                    "2"
                } else {
                    "1"
                }
            ))
            .weak(),
        )
        .wrap(),
    );
    ui.add(
        egui::Label::new(
            egui::RichText::new(format!("Copy used: {}", view.label))
                .small()
                .weak(),
        )
        .wrap(),
    );
    let (text, chip) = headline(&view.status);
    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new(text).strong());
        let label = chip_text(&view.status, view.overrides.as_ref());
        page_kit::status_chip(ui, &label, chip);
    });
    let only_keyboard = keyboard_only_labels(&view.status);
    if view.status.verdict == PadVerdict::Partial && !only_keyboard.is_empty() {
        ui.add(
            egui::Label::new(
                egui::RichText::new(format!(
                    "Only on the keyboard: {}. Applying adds the controller beside them; your keyboard buttons stay.",
                    only_keyboard.join(", ")
                ))
                .small(),
            )
            .wrap(),
        );
    }
    let odd = unrecognised_labels(&view.status);
    if !odd.is_empty() {
        ui.add(
            egui::Label::new(
                egui::RichText::new(format!(
                    "Left alone (a binding EmuWiz doesn't recognise): {}.",
                    odd.join(", ")
                ))
                .small(),
            )
            .wrap(),
        );
    }
    if let Some(note) = keyboard_note(&view.status) {
        ui.add(egui::Label::new(egui::RichText::new(note).small().weak()).wrap());
    }
    overrides_note(ui, view);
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
        // The emulator has not run yet: its own first-run setup must come
        // first, so EmuWiz does not create a partial settings file.
        ui.add(
            egui::Label::new(
                egui::RichText::new(format!(
                    "{0} hasn't created its settings yet. Start {0} once and finish its first-run setup, then come back here.",
                    view.target.name()
                ))
                .color(ui.visuals().warn_fg_color),
            )
            .wrap(),
        );
    } else {
        if view.status.verdict != PadVerdict::Controller {
            offer(ui, state, view, false);
        } else if view.status.keyboard_kept {
            // Ready, with the keyboard lines kept: the way to remove them.
            offer(ui, state, view, true);
        }
        streaming(ui, state, view);
    }
    message_line(ui, &state.message);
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
            let target = view.target;
            let spec = view.spec();
            spawn(state, ui.ctx(), move || {
                Message::Done(
                    same_copy(target, &dir, program.as_deref())
                        .and_then(|()| run_undo(target, spec, &ini, program.as_deref())),
                )
            });
        }
    }
    if view.can_undo || !view.other_undo.is_empty() {
        ui.add(
            egui::Label::new(
                egui::RichText::new("Undo takes back the newest change first.")
                    .small()
                    .weak(),
            )
            .wrap(),
        );
    }
    undo_earlier(ui, state, view.target, view.spec(), &view.other_undo);
    ui.add(
        egui::Label::new(
            egui::RichText::new(
                if view.status.keyboard_kept {
                    "EmuWiz can't press your buttons. After applying, start a game and try them yourself. If only one of the keyboard and the controller responds, press Undo or use the box above."
                } else {
                    "EmuWiz can't press your buttons. After applying, start a game and try them yourself. If something doesn't respond, press Undo."
                },
            )
            .small()
            .weak(),
        )
        .wrap(),
    );
}

/// A chosen controller profile or games with their own controller settings
/// replace these buttons: said plainly, with the names under Details.
fn overrides_note(ui: &mut egui::Ui, view: &View) {
    let Some(found) = &view.overrides else {
        return;
    };
    let Some(note) = found.note() else {
        return;
    };
    ui.add(egui::Label::new(egui::RichText::new(note).color(ui.visuals().warn_fg_color)).wrap());
    if !found.names.is_empty() {
        egui::CollapsingHeader::new("Details")
            .id_salt("v2_duckstation_controller_overrides")
            .show(ui, |ui| {
                ui.label(egui::RichText::new("Games with their own controller settings:").small());
                for name in &found.names {
                    ui.label(egui::RichText::new(name).small());
                }
                if found.games > found.names.len() {
                    ui.label(
                        egui::RichText::new(format!(
                            "and {} more",
                            found.games - found.names.len()
                        ))
                        .small(),
                    );
                }
            });
    }
}

/// The table whose journal holds `target`'s changes (both DuckStation tables
/// share one journal).
fn spec_of(target: Target) -> &'static PadSpec {
    match target {
        Target::Pcsx2 => &controller::PCSX2,
        Target::DuckStation => &duckstation::ANALOG,
    }
}

/// Changes EmuWiz made that can still be undone, newest first.
fn earlier_undo(target: Target) -> Vec<controller::Undoable> {
    stores(target)
        .map(|s| controller::undoable_files_for(spec_of(target), &s))
        .unwrap_or_default()
}

/// A short name for the copy an earlier change belongs to: its program's file
/// name, else the settings folder's name.
fn copy_name(earlier: &controller::Undoable) -> String {
    let path = earlier
        .program
        .as_deref()
        .or_else(|| earlier.ini.parent())
        .unwrap_or(&earlier.ini);
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| earlier.ini.display().to_string())
}

/// One button per file with an earlier change, on a copy that is not the one
/// shown.
fn undo_earlier(
    ui: &mut egui::Ui,
    state: &mut ControllerState,
    target: Target,
    spec: &'static PadSpec,
    list: &[controller::Undoable],
) {
    for earlier in list {
        ui.add_space(4.0);
        if ui
            .add_enabled(
                !state.working,
                egui::Button::new(format!(
                    "Undo on the {} you used before ({})",
                    target.name(),
                    copy_name(earlier)
                )),
            )
            .on_hover_text(format!(
                "{}\nIf that settings file changed since EmuWiz's change, only the buttons EmuWiz set and nobody has touched since are taken back, and the others are listed.",
                earlier.ini.display()
            ))
            .clicked()
        {
            state.working = true;
            let ini = earlier.ini.clone();
            let program = earlier.program.clone();
            spawn(state, ui.ctx(), move || {
                Message::Done(run_undo(target, spec, &ini, program.as_deref()))
            });
        }
    }
}

fn offer(ui: &mut egui::Ui, state: &mut ControllerState, view: &View, ready: bool) {
    let device = state
        .device
        .get_or_insert_with(|| view.status.devices.first().copied().unwrap_or(0));
    let mut d = *device;
    if !ready {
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
                    "The emulator counts game controllers from 0 in the order the system lists them. EmuWiz doesn't open input devices, so it can't tell which pad is number 0. If the wrong pad responds, Undo and try another number.",
                )
                .small()
                .weak(),
            )
            .wrap(),
        );
    }
    let device = *device;
    let has_keyboard = view.status.rows.iter().any(|r| {
        r.bindings
            .iter()
            .any(|b| b.starts_with("Keyboard/") || b.starts_with("Pointer-"))
    });
    let has_mouse = view
        .status
        .rows
        .iter()
        .any(|r| r.bindings.iter().any(|b| b.starts_with("Pointer-")));
    let before = state.replace_keyboard;
    if has_keyboard {
        ui.checkbox(
            &mut state.replace_keyboard,
            if has_mouse {
                "Remove my keyboard and mouse buttons and use only the controller"
            } else {
                "Remove my keyboard buttons and use only the controller"
            },
        );
    } else {
        state.replace_keyboard = false;
    }
    if before != state.replace_keyboard {
        state.plan = None;
    }
    if ready && !state.replace_keyboard {
        // Nothing to change unless the person asks for the keyboard to go.
        return;
    }
    let mode = if state.replace_keyboard {
        Mode::ReplaceKeyboard
    } else {
        Mode::BesideKeyboard
    };
    if state
        .plan
        .as_ref()
        .is_none_or(|(d, m, _)| *d != device || *m != mode)
    {
        state.plan = Some((
            device,
            mode,
            controller::plan_for(
                view.spec(),
                view.text.as_deref().unwrap_or_default(),
                device,
                mode,
            ),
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
            if unrecognised_labels(&view.status).is_empty() {
                ui.label("Nothing to add: every button already works with a controller.");
            } else {
                ui.label("Nothing to add for the buttons EmuWiz recognises; the others are named above and left alone.");
            }
        }
        Ok(changes) => {
            if ready {
                let mut keys: Vec<&str> = changes
                    .iter()
                    .filter(|c| c.kind == controller::ChangeKind::RemoveLine)
                    .map(|c| c.key.as_str())
                    .collect();
                keys.sort_unstable();
                keys.dedup();
                ui.label(format!(
                    "{} keyboard button(s) will be removed; the controller stays.",
                    keys.len()
                ));
            }
            for line in controller::preview_lines(&changes) {
                ui.add(egui::Label::new(egui::RichText::new(line).small()).wrap());
            }
            ui.add(
                egui::Label::new(
                    egui::RichText::new(
                        if mode == Mode::ReplaceKeyboard {
                            "Keyboard buttons shown above are replaced; buttons already on a controller are kept. Deadzone, sensitivity and rumble strength are not touched. The emulator must be closed."
                        } else {
                            "Your keyboard buttons stay and keep working; the controller is added beside them. Buttons already on a controller are kept. Deadzone, sensitivity and rumble strength are not touched. The emulator must be closed."
                        },
                    )
                    .small()
                    .weak(),
                )
                .wrap(),
            );
            if ui
                .add_enabled(
                    !state.working,
                    egui::Button::new(format!("Apply to all {} games", view.target.console())),
                )
                .clicked()
            {
                state.working = true;
                let ini = view.ini.clone();
                let program = view.program.clone();
                let dir = view.dir.clone();
                let target = view.target;
                let spec = view.spec();
                spawn(state, ui.ctx(), move || {
                    Message::Done(run_apply(
                        target,
                        spec,
                        &ini,
                        &dir,
                        program.as_deref(),
                        &changes,
                    ))
                });
            }
        }
    }
}

/// The copy's own program for the running check (none for a Flatpak, whose
/// program is only the `flatpak` launcher).
fn program_of(
    found: &archivefs_core::apollo::pcsx2::installation::PlayInstallation,
) -> Option<PathBuf> {
    (found.installation_type != Pcsx2InstallationType::FlatpakUser
        && found.installation_type != Pcsx2InstallationType::FlatpakSystem)
        .then(|| found.executable.clone())
}

/// The PCSX2 Play starts must still be the copy the panel showed: the player
/// may have chosen another one in Emulator Setup since. Looked up again on the
/// worker, right before anything is written.
fn same_copy(
    target: Target,
    shown: &std::path::Path,
    shown_program: Option<&std::path::Path>,
) -> Result<(), String> {
    match target {
        Target::Pcsx2 => same_copy_as(shown, shown_program, ps2_style::installation()),
        Target::DuckStation => {
            let now = duckstation::installation::play_installation()?;
            if now.config_dir == shown && now.program.as_deref() == shown_program {
                Ok(())
            } else {
                Err("You chose a different DuckStation in Emulator Setup. EmuWiz has reloaded this page; check it and try again.".into())
            }
        }
    }
}

/// Same settings folder and same program: the running check must look at the
/// copy whose file is about to change.
fn same_copy_as(
    shown: &std::path::Path,
    shown_program: Option<&std::path::Path>,
    now: Result<archivefs_core::apollo::pcsx2::installation::PlayInstallation, String>,
) -> Result<(), String> {
    let now = now?;
    if now.config_dir == shown && program_of(&now).as_deref() == shown_program {
        Ok(())
    } else {
        Err("You chose a different PCSX2 in Emulator Setup. EmuWiz has reloaded this page; check it and try again.".into())
    }
}

fn run_apply(
    target: Target,
    spec: &PadSpec,
    ini: &std::path::Path,
    dir: &std::path::Path,
    program: Option<&std::path::Path>,
    changes: &[Change],
) -> Result<String, String> {
    same_copy(target, dir, program)?;
    let report =
        controller::apply_with_program_for(spec, &stores(target)?, ini, program, changes, &|| {
            target.run_state(program)
        })?;
    Ok(format!(
        "Done: {} setting(s) changed or added. A backup is kept, and you can Undo.",
        report.written
    ))
}

fn run_undo(
    target: Target,
    spec: &PadSpec,
    ini: &std::path::Path,
    program: Option<&std::path::Path>,
) -> Result<String, String> {
    let undone = controller::undo_for(spec, &stores(target)?, ini, &|| target.run_state(program))?;
    undone_text(target, undone)
}

fn undone_text(target: Target, undone: Option<controller::UndoReport>) -> Result<String, String> {
    let with_note = |text: String, note: &Option<String>| match note {
        Some(n) => format!("{text} {n}"),
        None => text,
    };
    match undone {
        None => Ok("Nothing to undo.".into()),
        Some(r) if r.restored_exactly => Ok(format!(
            "Undone: {}'s settings are exactly as they were.",
            target.name()
        )),
        Some(r) if r.left.is_empty() => Ok(with_note(
            format!(
                "Undone: {} setting(s) taken back. Everything else was kept.",
                r.restored.len()
            ),
            &r.note,
        )),
        Some(r) => Ok(with_note(
            format!(
                "Undone: {} setting(s) taken back. Left as you have them now: {}.",
                r.restored.len(),
                r.left.join(", ")
            ),
            &r.note,
        )),
    }
}

/// "Also work while streaming": the same layout for a second controller
/// number, added as extra lines. Available even when the pad is already set up.
fn streaming(ui: &mut egui::Ui, state: &mut ControllerState, view: &View) {
    if view.status.pad_type.as_deref() != Some(view.spec().standard_type) {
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
                        "The emulator gives each controller a number in the order it sees them, and frees the number when it disconnects. EmuWiz can't tell which number a stream's controller will get.",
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
                    controller::plan_second_pad_for(
                        view.spec(),
                        view.text.as_deref().unwrap_or_default(),
                        device,
                    ),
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
                                "With two numbers, a game's rumble goes to both controllers when both are connected. The emulator must be closed.",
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
                        let target = view.target;
                        let spec = view.spec();
                        spawn(state, ui.ctx(), move || {
                            Message::Done(run_apply(
                                target,
                                spec,
                                &ini,
                                &dir,
                                program.as_deref(),
                                &changes,
                            ))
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

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::apollo::pcsx2::installation::PlayInstallation;
    use archivefs_core::launch::installation::LaunchInstallation;
    use std::time::{Duration, Instant};

    fn installation(dir: &str) -> PlayInstallation {
        PlayInstallation {
            profile_id: "p".into(),
            installation_type: Pcsx2InstallationType::Native,
            config_dir: PathBuf::from(dir),
            executable: PathBuf::from("/apps/pcsx2"),
            installation: LaunchInstallation::Native,
        }
    }

    #[test]
    fn a_write_is_refused_when_the_chosen_copy_changed() {
        let shown = std::path::Path::new("/cfg/old");
        let prog = Some(std::path::Path::new("/apps/pcsx2"));
        assert!(same_copy_as(shown, prog, Ok(installation("/cfg/old"))).is_ok());
        let e = same_copy_as(shown, prog, Ok(installation("/cfg/new"))).unwrap_err();
        assert!(e.contains("different PCSX2"), "{e}");
        // Same settings folder, other program: the running check would look at the wrong one.
        let other = Some(std::path::Path::new("/apps/other/pcsx2"));
        assert!(same_copy_as(shown, other, Ok(installation("/cfg/old"))).is_err());
        let e = same_copy_as(
            shown,
            prog,
            Err("Choose which PCSX2 to use in Emulator Setup.".into()),
        )
        .unwrap_err();
        assert!(e.contains("Choose which PCSX2"), "{e}");
    }

    #[test]
    fn an_error_view_is_read_again_but_only_while_the_section_is_open() {
        let now = Instant::now();
        let mut state = ControllerState {
            view: Some(Err("Choose which PCSX2 to use in Emulator Setup.".into())),
            loaded_at: Some(now),
            ..ControllerState::default()
        };
        let later = now + REREAD + Duration::from_secs(1);
        assert!(load_due(&state, true, later));
        assert!(!load_due(&state, false, later), "closed section: no read");
        assert!(!load_due(&state, true, now), "not before the interval");
        state.loading = true;
        assert!(!load_due(&state, true, later), "one read at a time");
        state.loading = false;
        state.working = true;
        assert!(!load_due(&state, true, later), "not while a change runs");
    }

    #[test]
    fn a_finished_read_clears_the_old_previews_and_never_leaves_loading_set() {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut state = ControllerState {
            loading: true,
            plan: Some((0, Mode::BesideKeyboard, Ok(Vec::new()))),
            second_plan: Some((1, Ok(Vec::new()))),
            rx: Some(rx),
            ..ControllerState::default()
        };
        tx.send(Message::Loaded(Box::new(Loaded {
            view: Err("x".into()),
            earlier: Vec::new(),
        })))
        .unwrap();
        poll(&mut state);
        assert!(!state.loading && state.plan.is_none() && state.second_plan.is_none());
        assert!(state.loaded_at.is_some());
        // A change that finishes while a read was started also ends loading.
        let (tx, rx) = std::sync::mpsc::channel();
        state.loading = true;
        state.working = true;
        state.rx = Some(rx);
        tx.send(Message::Done(Ok("done".into()))).unwrap();
        poll(&mut state);
        assert!(!state.loading && !state.working && state.view.is_none());
    }

    fn candidate(
        target: archivefs_core::launch::LaunchTarget,
    ) -> super::super::native_workflows::PlaySource {
        use archivefs_core::launch::{
            CandidatePreference, FirmwareReadiness, LaunchCandidate, LaunchContentRef,
            LaunchReadiness,
        };
        super::super::native_workflows::PlaySource::Candidate {
            candidate: Box::new(LaunchCandidate {
                target,
                content: LaunchContentRef {
                    kind: None,
                    container: None,
                    resolved_path: Some("/roms/game.chd".into()),
                    requires_mount: false,
                    provenance: "test".into(),
                },
                firmware: FirmwareReadiness::NotRequired,
                blockers: vec![],
                warnings: vec![],
                readiness: LaunchReadiness::Ready,
                preference: CandidatePreference::SoleEligible,
            }),
            stamp: None,
        }
    }

    fn standalone(adapter_id: &'static str) -> archivefs_core::launch::LaunchTarget {
        archivefs_core::launch::LaunchTarget::Standalone {
            adapter_id,
            profile_id: "x".into(),
            profile_path: None,
        }
    }

    fn says(g: Gate) -> Option<String> {
        match g {
            Gate::Show => None,
            Gate::Say(line) => Some(line),
        }
    }

    #[test]
    fn the_panel_shows_only_when_play_starts_the_game_in_that_emulator() {
        use archivefs_core::emulator_environment::retroarch::{
            ProfileKind, ProfileRef, ProfileScope,
        };
        use archivefs_core::launch::LaunchTarget;
        // The emulator Play uses: shown.
        assert!(
            says(gate(
                Target::DuckStation,
                &candidate(standalone("duckstation"))
            ))
            .is_none()
        );
        assert!(says(gate(Target::Pcsx2, &candidate(standalone("pcsx2")))).is_none());
        // Another standalone emulator: said, never this emulator's settings.
        let line = says(gate(Target::DuckStation, &candidate(standalone("pcsx2")))).unwrap();
        assert_eq!(
            line,
            "This game plays in PCSX2, which has its own controller settings."
        );
        // RetroArch, for a PlayStation 1 game and for a PlayStation 2 game.
        let retroarch = || {
            candidate(LaunchTarget::RetroArchCore {
                profile: ProfileRef {
                    profile_kind: ProfileKind::Native,
                    scope: ProfileScope::User,
                },
                core_stem: "swanstation".into(),
                platform_id: "PSX",
            })
        };
        for target in [Target::DuckStation, Target::Pcsx2] {
            assert_eq!(
                says(gate(target, &retroarch())).unwrap(),
                "This game plays in RetroArch, which has its own controller settings."
            );
        }
    }

    #[test]
    fn nothing_is_offered_while_the_emulator_is_unknown() {
        use super::super::native_workflows::PlaySource;
        for source in [
            PlaySource::Waiting,
            PlaySource::WillAsk,
            PlaySource::NotCovered,
        ] {
            for target in [Target::DuckStation, Target::Pcsx2] {
                assert!(says(gate(target, &source)).is_some());
            }
        }
        let card = PlaySource::Card {
            headline: "No emulator is installed.".into(),
            explanation: String::new(),
            action: None,
        };
        let line = says(gate(Target::Pcsx2, &card)).unwrap();
        assert!(line.contains("No emulator is installed)"), "{line}");
    }

    #[test]
    fn the_panel_picks_the_emulator_by_platform() {
        assert_eq!(
            target_for_platform("Sony - PlayStation 2"),
            Some(Target::Pcsx2)
        );
        assert_eq!(
            target_for_platform("Sony - PlayStation"),
            Some(Target::DuckStation)
        );
        for other in [
            "Sony - PlayStation 3",
            "Sony - PlayStation Portable",
            "Sony - PlayStation Vita",
            "Sega - Dreamcast",
        ] {
            assert_eq!(target_for_platform(other), None, "{other}");
        }
    }

    #[test]
    fn undo_texts_name_the_emulator() {
        let exact = controller::UndoReport {
            restored: vec!["x".into()],
            left: Vec::new(),
            restored_exactly: true,
            note: None,
        };
        assert_eq!(
            undone_text(Target::DuckStation, Some(exact)).unwrap(),
            "Undone: DuckStation's settings are exactly as they were."
        );
    }

    #[test]
    fn ready_chip_and_keyboard_note_follow_the_buttons_for_both_emulators() {
        let status = |verdict, keyboard_kept| PadStatus {
            pad_type: None,
            rows: Vec::new(),
            verdict,
            devices: vec![0],
            keyboard_kept,
            other_pad_type: false,
        };
        let both = status(PadVerdict::Controller, true);
        assert_eq!(chip_label(&both), "Ready");
        assert_eq!(
            keyboard_note(&both),
            Some("Your keyboard buttons are kept too.")
        );
        let clean = status(PadVerdict::Controller, false);
        assert_eq!(chip_label(&clean), "Ready");
        assert_eq!(keyboard_note(&clean), None);
        let missing = status(PadVerdict::Partial, false);
        assert_eq!(chip_label(&missing), "Needs setup");
        assert_eq!(keyboard_note(&missing), None);
    }

    #[test]
    fn a_fully_bound_pad_with_keyboard_only_buttons_says_so_instead_of_all_mapped() {
        let row = |label: &'static str, binding: &str| controller::PadRow {
            key: label,
            label,
            essential: true,
            bindings: vec![binding.into()],
        };
        let status = PadStatus {
            pad_type: None,
            rows: vec![row("Cross", "SDL-0/A"), row("Start", "Keyboard/Enter")],
            verdict: PadVerdict::Partial,
            devices: vec![0],
            keyboard_kept: false,
            other_pad_type: false,
        };
        assert_eq!(
            partial_headline(&status),
            "1 of 2 buttons use a game controller; 1 still uses only the keyboard."
        );
    }

    #[test]
    fn keyboard_or_mouse_is_said_only_for_the_buttons_counted_as_keyboard_only() {
        let row = |label: &'static str, bindings: &[&str]| controller::PadRow {
            key: label,
            label,
            essential: true,
            bindings: bindings.iter().map(|b| b.to_string()).collect(),
        };
        let status = |rows| PadStatus {
            pad_type: None,
            rows,
            verdict: PadVerdict::Partial,
            devices: vec![0],
            keyboard_kept: false,
            other_pad_type: false,
        };
        // A mouse line on a button that also has a controller binding: the
        // keyboard-only buttons are still pure keyboard.
        let mouse_on_a_controller_button = status(vec![
            row("Cross", &["SDL-0/A", "Pointer-0/Button1"]),
            row("Start", &["Keyboard/Enter"]),
        ]);
        assert_eq!(
            partial_headline(&mouse_on_a_controller_button),
            "1 of 2 buttons use a game controller; 1 still uses only the keyboard."
        );
        // A mouse line on a keyboard-only button does say it.
        let mouse_on_a_keyboard_button = status(vec![
            row("Cross", &["SDL-0/A"]),
            row("Start", &["Keyboard/Enter", "Pointer-0/Button1"]),
        ]);
        assert_eq!(
            partial_headline(&mouse_on_a_keyboard_button),
            "1 of 2 buttons use a game controller; 1 still uses only the keyboard or mouse."
        );
    }

    #[test]
    fn ready_is_not_said_when_a_profile_or_game_setup_replaces_the_pad() {
        let ready = PadStatus {
            pad_type: None,
            rows: Vec::new(),
            verdict: PadVerdict::Controller,
            devices: vec![0],
            keyboard_kept: false,
            other_pad_type: false,
        };
        assert_eq!(chip_text(&ready, None), "Ready");
        let profile = duckstation::Overrides {
            profile: Some("Couch".into()),
            games: 0,
            names: Vec::new(),
            couldnt_check: false,
        };
        assert_eq!(chip_text(&ready, Some(&profile)), "Uses profile Couch");
        let games = duckstation::Overrides {
            profile: None,
            games: 2,
            names: Vec::new(),
            couldnt_check: false,
        };
        assert_eq!(chip_text(&ready, Some(&games)), "Some games differ");
    }

    #[test]
    fn nothing_starts_while_a_read_or_a_change_is_under_way() {
        let mut state = ControllerState::default();
        assert!(!state.busy());
        state.loading = true;
        assert!(state.busy());
        state.loading = false;
        state.working = true;
        assert!(state.busy());
    }
}
