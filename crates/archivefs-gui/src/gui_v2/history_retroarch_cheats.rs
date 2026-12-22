//! GUI-v2 History: RetroArch cheat files the Cheat Finder wrote or updated,
//! with Undo. No undo engine of its own: records and Undo are
//! [`native_undo`], which reads the cheat installer's journals and runs the
//! existing exact-match rollback, or takes out only our cheats once the file
//! has changed. A running RetroArch, or a cheat that cannot be told for sure,
//! is refused there and explained here; nothing is ever forced.
//!
//! Reading and undoing run off the UI thread.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use archivefs_core::cheat_finder::native_undo::{self, CheatFileRecord, UndoState};
use eframe::egui;

use super::history_view::format_time;

/// How stale the list may get while the page stays open.
const REFRESH_AFTER: Duration = Duration::from_secs(5);

/// Where the records are, RetroArch's cheat folder now, and whether
/// RetroArch is closed.
#[derive(Clone)]
pub(super) struct Source {
    pub data_dir: PathBuf,
    pub target_root: Result<PathBuf, String>,
    pub idle: fn(&Path) -> Result<(), String>,
    /// RetroArch switches on a game's enabled cheats by itself; `None` when
    /// its setting is not known.
    pub applies_on_load: Option<bool>,
    /// This RetroArch's cores: file name without `_libretro`, and the file.
    pub cores: Vec<(String, PathBuf)>,
    /// Asks a core whether it reads that cheat folder.
    pub reads_folder: fn(&Path, &str) -> Result<(), String>,
}

/// The person's own (never in tests).
#[cfg(not(test))]
pub(super) fn real_source() -> Option<Source> {
    use archivefs_core::cheat_finder::{cheat_store::CheatStore, native_export, running_guard};
    use archivefs_core::launch::libretro_probe::CurrentExecutableLauncher;
    let target = native_export::discover_target(&native_export::RULES[0]);
    Some(Source {
        data_dir: CheatStore::default_root().ok()?.parent()?.to_path_buf(),
        applies_on_load: target.as_ref().ok().and_then(|t| t.applies_on_load),
        cores: target.as_ref().map(|t| t.cores.clone()).unwrap_or_default(),
        reads_folder: |core, folder| {
            native_export::core_reads_folder(core, folder, &CurrentExecutableLauncher)
        },
        target_root: target.map(|t| t.cheat_root),
        idle: running_guard::retroarch_idle,
    })
}

#[derive(Default)]
pub(super) struct State {
    records: Vec<CheatFileRecord>,
    warnings: Vec<String>,
    loading: Option<Receiver<(Vec<CheatFileRecord>, Vec<String>)>>,
    undoing: Option<(String, Receiver<Result<String, String>>)>,
    loaded_at: Option<Instant>,
    /// The run whose Undo waits for its confirmation.
    confirm: Option<String>,
    /// The last Undo's run and result, shown in that record.
    notice: Option<(String, Result<String, String>)>,
    #[cfg(test)]
    pub(super) test_source: Option<Source>,
}

impl State {
    /// Finds the source on the worker thread (it reads RetroArch's setup).
    fn source(&self) -> impl FnOnce() -> Option<Source> + Send + use<> {
        #[cfg(test)]
        {
            let given = self.test_source.clone();
            move || given
        }
        #[cfg(not(test))]
        real_source
    }

    /// Applies a finished load or Undo.
    pub(super) fn poll(&mut self, context: &egui::Context) {
        if let Some((run_id, receiver)) = &self.undoing {
            let run_id = run_id.clone();
            match receiver.try_recv() {
                Ok(said) => {
                    self.notice = Some((run_id, said));
                    self.undoing = None;
                    self.loading = None;
                    self.ensure_fresh(context, true);
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.undoing = None;
                    self.notice = Some((
                        run_id,
                        Err("Undo stopped unexpectedly; check the file.".into()),
                    ));
                    self.ensure_fresh(context, true);
                }
            }
        }
        if let Some(receiver) = &self.loading {
            match receiver.try_recv() {
                Ok((records, warnings)) => {
                    self.records = records;
                    self.warnings = warnings;
                    self.loading = None;
                    self.loaded_at = Some(Instant::now());
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.loading = None,
            }
        }
    }

    /// Starts a (re)load when none is running and the data is old or missing.
    pub(super) fn ensure_fresh(&mut self, context: &egui::Context, force: bool) {
        let stale = self
            .loaded_at
            .is_none_or(|loaded| loaded.elapsed() > REFRESH_AFTER);
        if self.loading.is_some() || self.undoing.is_some() || !(force || stale) {
            return;
        }
        #[cfg(test)]
        if self.test_source.is_none() {
            return;
        }
        let source = self.source();
        let (sender, receiver) = mpsc::channel();
        self.loading = Some(receiver);
        let context = context.clone();
        std::thread::spawn(move || {
            let _ = sender.send(
                source().map_or_else(Default::default, |s| native_undo::records(&s.data_dir)),
            );
            context.request_repaint();
        });
    }

    pub(super) fn is_loading(&self) -> bool {
        self.loading.is_some()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.records.is_empty() && self.warnings.is_empty()
    }

    fn start_undo(&mut self, run_id: String, context: &egui::Context) {
        self.confirm = None;
        self.notice = None;
        let source = self.source();
        let (sender, receiver) = mpsc::channel();
        self.undoing = Some((run_id.clone(), receiver));
        let context = context.clone();
        std::thread::spawn(move || {
            let said = match source() {
                None => Err("EmuWiz's data folder was not found".to_string()),
                Some(s) => s
                    .target_root
                    .and_then(|root| native_undo::undo(&s.data_dir, &run_id, &root, &s.idle)),
            };
            let _ = sender.send(said);
            context.request_repaint();
        });
    }

    /// Paints the section (nothing when there is nothing to show).
    pub(super) fn show(&mut self, ui: &mut egui::Ui) {
        if self.is_empty() {
            return;
        }
        ui.add_space(8.0);
        let busy = self.undoing.is_some();
        ui.horizontal_wrapped(|ui| {
            ui.heading("RetroArch cheat files");
            if ui
                .add_enabled(
                    !busy && !self.is_loading(),
                    egui::Button::new("Refresh cheat files"),
                )
                .clicked()
            {
                self.ensure_fresh(ui.ctx(), true);
            }
            if busy || self.is_loading() {
                ui.spinner();
            }
        });
        ui.label(
            "Cheats EmuWiz added to RetroArch's cheat files, or switched on or off there. While \
             RetroArch is closed, Undo puts back exactly what was there before. Once you have \
             played and RetroArch has saved the file, it changes back only what EmuWiz did. Your \
             own cheats and changes are never discarded.",
        );
        for warning in &self.warnings {
            ui.weak(warning);
        }
        let mut ask = None;
        let mut cancel = false;
        let mut go = None;
        for record in &self.records {
            ui.push_id(("retroarch-cheat-file", &record.run_id), |ui| {
                crate::ui::components::card(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.strong(format!(
                            "{} · {}",
                            if let Some(on) = record.switched {
                                if on {
                                    "Cheat switched on in the RetroArch file"
                                } else {
                                    "Cheat switched off in the RetroArch file"
                                }
                            } else if record.took_out {
                                "Cheats taken out of the RetroArch file"
                            } else if record.update && record.did.is_empty() {
                                // What was written can no longer be read back.
                                "RetroArch cheat file changed"
                            } else if record.update {
                                "Cheats added to the RetroArch file"
                            } else {
                                "RetroArch cheat file written"
                            },
                            record.game
                        ));
                        ui.label(match record.state {
                            UndoState::Available => "Undo available",
                            UndoState::AlreadyUndone => "Already undone",
                            UndoState::NothingToUndo => "Nothing to undo",
                            UndoState::Refused => "Cannot be undone",
                        });
                    });
                    ui.label(format_time(record.at));
                    for line in &record.did {
                        ui.label(format!("• {line}"));
                    }
                    for line in &record.why {
                        ui.label(line);
                    }
                    match &self.notice {
                        Some((run, Ok(said))) if *run == record.run_id => {
                            ui.label(said);
                        }
                        // Once the record itself says why not, that stands.
                        Some((run, Err(why)))
                            if *run == record.run_id && record.state == UndoState::Available =>
                        {
                            ui.colored_label(
                                ui.visuals().warn_fg_color,
                                format!("Not undone: {why}"),
                            );
                        }
                        _ => {}
                    }
                    ui.collapsing("Details", |ui| {
                        ui.monospace(record.destination.display().to_string());
                        ui.monospace(record.journal.display().to_string());
                    });
                    if record.state == UndoState::Available {
                        if self.confirm.as_deref() == Some(&record.run_id) {
                            ui.label(if record.switched.is_some() {
                                "Switch this cheat back? If you have switched it yourself since, \
                                 your own choice is changed too. Everything else in the file \
                                 stays. Close RetroArch first."
                            } else if record.back_again {
                                "Take this cheat out again? If you added it yourself, that is the \
                                 one that goes. Close RetroArch first."
                            } else if record.only_added {
                                "Take out only what EmuWiz added? Everything else in the file \
                                 stays. Close RetroArch first."
                            } else if record.took_out {
                                "Put back the file as it was before the cheats were taken out? \
                                 Close RetroArch first."
                            } else if record.update {
                                "Put back the file as it was before these cheats were added? \
                                 Close RetroArch first."
                            } else {
                                "Remove this cheat file? Close RetroArch first."
                            });
                            ui.horizontal(|ui| {
                                if ui
                                    .add_enabled(!busy, egui::Button::new("Yes, undo it"))
                                    .clicked()
                                {
                                    go = Some(record.run_id.clone());
                                }
                                if ui.button("Keep it").clicked() {
                                    cancel = true;
                                }
                            });
                        } else if ui.add_enabled(!busy, egui::Button::new("Undo…")).clicked() {
                            ask = Some(record.run_id.clone());
                        }
                    }
                });
            });
        }
        if cancel {
            self.confirm = None;
        }
        if ask.is_some() {
            self.confirm = ask;
        }
        if let Some(run_id) = go {
            self.start_undo(run_id, ui.ctx());
        }
    }
}

#[cfg(test)]
pub(super) mod tests;
