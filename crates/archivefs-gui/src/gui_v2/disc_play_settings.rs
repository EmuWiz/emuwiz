//! Blue Settings: how a zipped Xbox or Xbox 360 disc is played, and the
//! unpacked copies kept for it. Core does the work
//! ([`archivefs_core::disc_keep`]). The folder may be on a slow or absent
//! disk, so it is only listed or changed on a thread of its own.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use archivefs_core::disc_keep::{self, DiscPlayMode, DiscPlaySettings, KeptCopy};
use archivefs_core::ratarmount_runtime::{self, About};
use eframe::egui;

use crate::ui::theme;

#[derive(Default)]
pub(super) struct State {
    settings: Option<DiscPlaySettings>,
    /// `None` until the folder has been read.
    copies: Option<Vec<KeptCopy>>,
    pending: Option<Receiver<(Vec<KeptCopy>, Option<String>)>>,
    /// The copy the person is being asked about.
    removing: Option<PathBuf>,
    message: Option<String>,
    /// The egui pass this section was last drawn in: a gap means it was left
    /// and opened again, and the list is read afresh.
    last_pass: Option<u64>,
    ratarmount: Ratarmount,
}

/// Which Ratarmount opens archives. Looked at on a thread of its own: the
/// program may be started for it.
#[derive(Default)]
struct Ratarmount {
    about: Option<About>,
    pending: Option<Receiver<(About, Result<(), String>)>>,
    message: Option<String>,
}

/// What a press asks: a program, or the usual one again.
type Chosen = Option<PathBuf>;

impl Ratarmount {
    fn ask(&mut self, context: &egui::Context, choose: Option<Chosen>) {
        if cfg!(test) {
            return;
        }
        let (sender, receiver) = mpsc::channel();
        let context = context.clone();
        let started = std::thread::Builder::new()
            .name("ratarmount-look".into())
            .spawn(move || {
                let done = choose.map_or(Ok(()), |program| {
                    ratarmount_runtime::choose_corrected(program.as_deref())
                });
                drop(sender.send((ratarmount_runtime::about(), done)));
                context.request_repaint();
            });
        if started.is_ok() {
            self.pending = Some(receiver);
        }
    }

    fn show(&mut self, ui: &mut egui::Ui, reopened: bool) {
        if let Some(receiver) = &self.pending {
            match receiver.try_recv() {
                Ok((about, done)) => {
                    self.about = Some(about);
                    self.message = done.err();
                    self.pending = None;
                }
                Err(TryRecvError::Empty) => {
                    ui.ctx().request_repaint_after(Duration::from_millis(250));
                }
                Err(TryRecvError::Disconnected) => self.pending = None,
            }
        } else if reopened {
            self.ask(ui.ctx(), None);
        }
        ui.strong("Ratarmount, the program that opens archives in place");
        let busy = self.pending.is_some();
        let Some(about) = &self.about else {
            ui.label("Looking at it\u{2026}");
            return;
        };
        let mut choose = None;
        ui.label(&about.usual);
        if let Some(said) = &about.stands_in {
            ui.label(said);
        }
        if let Some((used, said)) = &about.chosen {
            if *used {
                ui.label(said);
            } else {
                ui.colored_label(theme::warning(ui), said);
            }
        }
        ui.horizontal_wrapped(|ui| {
            let pressed = ui
                .add_enabled(!busy, egui::Button::new("Choose another Ratarmount\u{2026}"))
                .on_hover_text("It is tried first, and used for every archive. Nothing is installed or replaced.")
                .clicked();
            if let Some(program) = crate::ui::picker::Dialog::new()
                .set_title("Choose a Ratarmount program")
                .of("corrected-ratarmount")
                .pick_file_if(ui.ctx(), pressed)
            {
                choose = Some(Some(program));
            }
            if about.chosen.is_some()
                && ui
                    .add_enabled(!busy, egui::Button::new("Use the usual one"))
                    .clicked()
            {
                choose = Some(None);
            }
        });
        if let Some(message) = &self.message {
            ui.colored_label(theme::warning(ui), message);
        }
        if let Some(choose) = choose {
            self.ask(ui.ctx(), Some(choose));
        }
    }
}

impl State {
    fn read(&mut self, context: &egui::Context, remove: Option<PathBuf>) {
        let Some(settings) = self.settings.clone() else {
            return;
        };
        if cfg!(test) {
            self.copies = Some(Vec::new());
            return;
        }
        let (sender, receiver) = mpsc::channel();
        let context = context.clone();
        let started = std::thread::Builder::new()
            .name("disc-kept".into())
            .spawn(move || {
                let reply = match settings.kept_folder() {
                    Ok(folder) => {
                        let error =
                            remove.and_then(|copy| disc_keep::remove_kept(&folder, &copy).err());
                        (disc_keep::kept_copies(&folder), error)
                    }
                    Err(error) => (Vec::new(), Some(error)),
                };
                drop(sender.send(reply));
                context.request_repaint();
            });
        if started.is_ok() {
            self.pending = Some(receiver);
        }
    }

    fn poll(&mut self, context: &egui::Context) {
        let Some(receiver) = &self.pending else {
            return;
        };
        match receiver.try_recv() {
            Ok((copies, error)) => {
                self.copies = Some(copies);
                self.message = error;
                self.pending = None;
            }
            Err(TryRecvError::Empty) => context.request_repaint_after(Duration::from_millis(250)),
            Err(TryRecvError::Disconnected) => self.pending = None,
        }
    }
}

const MODES: [(DiscPlayMode, &str, &str); 4] = [
    (
        DiscPlayMode::Automatic,
        "Automatic (recommended)",
        "Use a kept copy if there is one. Otherwise play in place when the disc allows it, or unpack it for this play.",
    ),
    (
        DiscPlayMode::Mount,
        "Mount",
        "Play from the ZIP in place. Only discs stored without compression can do this, and they can take several minutes to appear.",
    ),
    (
        DiscPlayMode::Temporary,
        "Temporary extraction",
        "Unpack for this play and remove the copy when the game closes.",
    ),
    (
        DiscPlayMode::Keep,
        "Keep extracted copy",
        "Unpack once and start from that copy afterwards, until you remove it.",
    ),
];

pub(super) fn show(ui: &mut egui::Ui, state: &mut State) {
    ui.collapsing(ratarmount_runtime::SETTINGS_PLACE, |ui| {
        let pass = ui.ctx().cumulative_pass_nr();
        let reopened = state
            .last_pass
            .replace(pass)
            .is_none_or(|last| pass > last + 1);
        state.poll(ui.ctx());
        let settings = state.settings.get_or_insert_with(|| {
            if cfg!(test) {
                DiscPlaySettings::default()
            } else {
                DiscPlaySettings::load()
            }
        });
        let before = settings.clone();
        for (mode, label, explanation) in MODES {
            ui.radio_value(&mut settings.mode, mode, label);
            ui.weak(explanation);
        }
        ui.add_space(6.0);
        ui.label(match &settings.keep_folder {
            Some(folder) => format!("Kept copies go to: {}", folder.display()),
            None => "Kept copies go to EmuWiz's cache folder.".to_string(),
        });
        ui.horizontal_wrapped(|ui| {
            let pick_clicked = ui.button("Choose folder…").clicked();
            if let Some(folder) = crate::ui::picker::Dialog::new()
                .set_title("Folder for unpacked disc copies")
                .pick_folder_if(ui.ctx(), pick_clicked)
            {
                settings.keep_folder = Some(folder);
            }
            if settings.keep_folder.is_some() && ui.button("Use EmuWiz's cache folder").clicked() {
                settings.keep_folder = None;
            }
        });
        ui.horizontal(|ui| {
            ui.label("Most space kept copies may use:");
            ui.add(
                egui::DragValue::new(&mut settings.limit_gb)
                    .range(0..=100_000)
                    .suffix(" GB"),
            );
        });
        ui.add_space(6.0);
        ui.strong("Discs in a 7z or RAR");
        ui.weak(
            "These cannot be played from directly. Automatic unpacks the one disc image to a temporary copy in EmuWiz's cache, checks the space first, and removes it when the game closes. Choose Mount for a system to try Ratarmount instead; if it cannot be used, EmuWiz says why and unpacks.",
        );
        ui.horizontal(|ui| {
            ui.label("Largest disc unpacked for one play:");
            ui.add(
                egui::DragValue::new(&mut settings.temporary_limit_gb)
                    .range(1..=100_000)
                    .suffix(" GB"),
            );
        });
        for system in ["GameCube", "Wii", "PS2", "PSP"] {
            ui.horizontal(|ui| {
                ui.label(format!("{system}:"));
                let current = settings.per_system.get(system).copied();
                let name = |mode: Option<DiscPlayMode>| match mode {
                    None => "Use the setting above",
                    Some(DiscPlayMode::Mount) => "Mount (Ratarmount)",
                    Some(DiscPlayMode::Temporary) => "Temporary extraction",
                    Some(_) => "Automatic",
                };
                egui::ComboBox::from_id_salt(("archive-way", system))
                    .selected_text(name(current))
                    .show_ui(ui, |ui| {
                        for option in [
                            None,
                            Some(DiscPlayMode::Automatic),
                            Some(DiscPlayMode::Mount),
                            Some(DiscPlayMode::Temporary),
                        ] {
                            if ui.selectable_label(current == option, name(option)).clicked() {
                                match option {
                                    Some(mode) => {
                                        settings.per_system.insert(system.to_string(), mode);
                                    }
                                    None => {
                                        settings.per_system.remove(system);
                                    }
                                }
                            }
                        }
                    });
            });
        }
        let changed = *settings != before;
        let moved = settings.keep_folder != before.keep_folder;
        let limit = settings.limit_bytes();
        if changed
            && !cfg!(test)
            && let Err(error) = settings.save()
        {
            *settings = before;
            state.message = Some(format!("The setting could not be saved: {error}"));
        }
        if moved {
            state.copies = None;
        }
        if (reopened || moved) && state.pending.is_none() {
            state.read(ui.ctx(), None);
        }
        ui.add_space(6.0);
        let busy = state.pending.is_some();
        let mut remove = None;
        match &state.copies {
            None => {
                ui.label("Looking for kept copies…");
            }
            Some(copies) => {
                let used: u64 = copies.iter().map(|copy| copy.bytes).sum();
                ui.strong(format!(
                    "Kept copies use {} of {} ({} kept).",
                    gigabytes(used),
                    gigabytes(limit),
                    copies.len()
                ));
                for copy in copies {
                    let name = copy.zip.file_name().map_or_else(
                        || copy.zip.display().to_string(),
                        |name| name.to_string_lossy().into_owned(),
                    );
                    ui.horizontal_wrapped(|ui| {
                        ui.label(format!("{name}: {}", gigabytes(copy.bytes)));
                        if state.removing.as_ref() == Some(&copy.folder) {
                            ui.label("Remove this unpacked copy? The ZIP and your saves stay.");
                            if ui.button("Remove copy").clicked() {
                                remove = Some(copy.folder.clone());
                            }
                            if ui.button("Keep it").clicked() {
                                state.removing = None;
                            }
                        } else if ui
                            .add_enabled(!busy, egui::Button::new("Remove…"))
                            .clicked()
                        {
                            state.removing = Some(copy.folder.clone());
                        }
                    });
                }
            }
        }
        ui.add_space(6.0);
        state.ratarmount.show(ui, reopened);
        if let Some(copy) = remove {
            state.removing = None;
            state.read(ui.ctx(), Some(copy));
        }
        if let Some(message) = &state.message {
            ui.colored_label(theme::warning(ui), message);
        }
    });
}

/// Decimal gigabytes, the unit the limit is set in.
fn gigabytes(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / 1_000_000_000.0)
}
