//! Firmware page: put the BIOS files RetroArch cores need into RetroArch's
//! system folder, from the one remembered BIOS folder.
//!
//! Preview first; the copy happens only when the button is pressed, never
//! moves, never overwrites a different file, and Undo removes only what it
//! copied. Reading the folder and copying run off the window's thread.

use archivefs_core::core_bios_setup::{self, CORE_BIOS, PlanItem, Step};
use eframe::egui;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};

type Previews = Vec<(&'static str, Vec<PlanItem>)>;

enum Answer {
    Start(Option<String>, Option<core_bios_setup::Proposal>),
    Previews(Previews),
    Done(String),
}

#[derive(Default)]
pub(super) struct CoreSetup {
    /// RetroArch system folders found from the installations' own settings.
    system_dirs: Vec<PathBuf>,
    destination: String,
    previews: Option<Previews>,
    working: Option<Receiver<Answer>>,
    message: Option<String>,
    /// Looked for once, when no folder is remembered yet.
    proposal: Option<core_bios_setup::Proposal>,
    proposal_asked: bool,
    /// Set when a copy or an undo has finished: what the emulators can find in their
    /// system folder changed, so the readiness answers built from it are due for a re-look.
    files_changed: bool,
}

/// Worker only: folders MAME already reads ROMs and BIOS from.
fn mame_folders() -> Vec<PathBuf> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return Vec::new();
    };
    [
        home.join(".mame/mame.ini"),
        home.join(".config/mame/mame.ini"),
    ]
    .iter()
    .filter_map(|file| std::fs::read_to_string(file).ok())
    .flat_map(|text| core_bios_setup::folders_from_mame_ini(&text))
    .collect()
}

/// The folder chosen last time, kept in one small text file next to the other settings.
fn destination_file() -> Option<PathBuf> {
    archivefs_core::app_dirs::config_path("core_bios_setup_destination.txt").ok()
}

fn saved_destination() -> Option<String> {
    let file = destination_file()?;
    // One short line; anything else is not ours.
    let meta = std::fs::symlink_metadata(&file).ok()?;
    if !meta.file_type().is_file() || meta.len() > 4096 {
        return None;
    }
    let text = std::fs::read_to_string(file).ok()?;
    let line = text.lines().next()?.trim().to_string();
    (!line.is_empty() && Path::new(&line).is_absolute()).then_some(line)
}

fn save_destination(folder: &Path) {
    if let Some(file) = destination_file() {
        if let Some(parent) = file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(file, format!("{}\n", folder.display()));
    }
}

fn journal_file() -> Option<PathBuf> {
    archivefs_core::app_dirs::config_path("core_bios_setup_journal.json").ok()
}

impl CoreSetup {
    /// Called every frame with what discovery found. One folder is prefilled;
    /// several are listed and the person picks.
    pub(super) fn set_system_dirs(&mut self, dirs: Vec<PathBuf>) {
        if self.destination.is_empty()
            && let [only] = dirs.as_slice()
        {
            self.destination = only.display().to_string();
        }
        self.system_dirs = dirs;
    }

    fn start(&mut self, ctx: &egui::Context, work: impl FnOnce() -> Answer + Send + 'static) {
        let (sender, receiver) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = sender.send(work());
            ctx.request_repaint();
        });
        self.working = Some(receiver);
    }

    /// True once after a copy or undo has finished.
    pub(super) fn take_files_changed(&mut self) -> bool {
        std::mem::take(&mut self.files_changed)
    }

    /// Returns the folder the person confirmed as their BIOS collection.
    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        bios_folder: Option<&Path>,
    ) -> Option<PathBuf> {
        let mut chosen = None;
        if let Some(Ok(answer)) = self.working.as_ref().map(Receiver::try_recv) {
            self.working = None;
            match answer {
                Answer::Start(saved, found) => {
                    self.proposal = found;
                    // What was chosen last time, unless something is already there.
                    if self.destination.is_empty()
                        && let Some(saved) = saved
                    {
                        self.destination = saved;
                    }
                }
                Answer::Previews(previews) => self.previews = Some(previews),
                Answer::Done(text) => {
                    self.files_changed = true;
                    self.message = Some(text);
                    self.previews = None;
                }
            }
        }
        if !self.proposal_asked && !cfg!(test) {
            // Once, on one worker: the destination chosen last time, and (only when no BIOS
            // folder is remembered yet) the collection MAME already reads.
            self.proposal_asked = true;
            let need_proposal = bios_folder.is_none();
            self.start(ui.ctx(), move || {
                Answer::Start(
                    saved_destination(),
                    need_proposal
                        .then(|| core_bios_setup::propose_collection(&mame_folders()))
                        .flatten(),
                )
            });
        }
        ui.separator();
        ui.strong("BIOS files for RetroArch cores");
        let Some(bios) = bios_folder.map(Path::to_path_buf) else {
            if let Some(found) = &self.proposal {
                ui.label(format!(
                    "EmuWiz found a folder that looks like your BIOS collection: {} ({} files \
                     recognised by name).",
                    found.folder.display(),
                    found.recognised
                ));
                if ui.button("Use this folder").clicked() {
                    chosen = Some(found.folder.clone());
                }
                ui.small("EmuWiz only reads it. Or pick another folder above.");
            } else {
                ui.small("Pick your BIOS folder above first. EmuWiz then shows what it can set up for RetroArch.");
            }
            return chosen;
        };
        crate::widgets::folder_picker(ui, "RetroArch system folder", &mut self.destination);
        for dir in self.system_dirs.clone() {
            if ui.small_button(format!("Use {}", dir.display())).clicked() {
                self.destination = dir.display().to_string();
                self.previews = None;
            }
        }
        ui.small(
            "EmuWiz copies (never moves) files from your BIOS folder. A file already there is \
             never replaced, and Undo removes only what was copied.",
        );
        let destination = PathBuf::from(self.destination.trim());
        let busy = self.working.is_some();
        if ui
            .add_enabled(
                !busy && !destination.as_os_str().is_empty(),
                egui::Button::new("Show what would be copied"),
            )
            .clicked()
        {
            let (bios, destination) = (bios.clone(), destination.clone());
            self.start(ui.ctx(), move || {
                save_destination(&destination);
                Answer::Previews(
                    CORE_BIOS
                        .iter()
                        .filter_map(|entry| {
                            core_bios_setup::preview(&bios, &destination, entry.system)
                                .map(|plan| (entry.system, plan))
                        })
                        .collect(),
                )
            });
        }
        if busy {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Working…");
            });
        }
        if let Some(previews) = &self.previews {
            let mut copyable = 0;
            for (system, plan) in previews {
                if plan.iter().all(|item| item.step == Step::NotInFolder) {
                    continue;
                }
                ui.label(*system);
                for item in plan.iter().filter(|item| item.step != Step::NotInFolder) {
                    copyable += usize::from(item.step == Step::Copy);
                    ui.small(format!("   {}", item.sentence()));
                }
            }
            if copyable == 0 {
                ui.small("Nothing needs copying.");
            } else if ui
                .add_enabled(!busy, egui::Button::new(format!("Copy {copyable} file(s)")))
                .clicked()
            {
                let items: Vec<PlanItem> = previews
                    .iter()
                    .flat_map(|(_, plan)| plan.iter().cloned())
                    .collect();
                self.start(ui.ctx(), move || {
                    let Some(journal) = journal_file() else {
                        return Answer::Done(
                            "EmuWiz's settings folder was not found, so nothing was copied.".into(),
                        );
                    };
                    Answer::Done(
                        match core_bios_setup::apply(&items, &destination, &journal) {
                            Ok(done) => format!(
                                "Copied {} file(s). Your BIOS folder was not changed.",
                                done.copied.len()
                            ),
                            Err(error) => error,
                        },
                    )
                });
            }
        }
        if journal_file().is_some_and(|file| file.exists())
            && ui
                .add_enabled(!busy, egui::Button::new("Undo the last copy"))
                .clicked()
        {
            self.start(ui.ctx(), || {
                let Some(journal) = journal_file() else {
                    return Answer::Done(String::new());
                };
                Answer::Done(match core_bios_setup::undo(&journal) {
                    Ok((removed, 0)) => format!("Removed the {removed} file(s) that were copied."),
                    Ok((removed, kept)) => format!(
                        "Removed {removed} file(s); {kept} were changed since and were kept."
                    ),
                    Err(error) => error,
                })
            });
        }
        if let Some(message) = &self.message {
            ui.colored_label(egui::Color32::from_rgb(70, 150, 85), message);
        }
        chosen
    }
}
