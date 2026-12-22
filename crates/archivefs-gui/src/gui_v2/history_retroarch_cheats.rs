//! GUI-v2 History: RetroArch cheat files the Cheat Finder wrote or updated,
//! with Undo. No undo engine of its own: records and Undo are
//! [`native_undo`], which reads the cheat installer's journals and runs the
//! existing exact-match rollback, or takes out only our cheats once the file
//! has changed. A running RetroArch, or a cheat that cannot be told for sure,
//! is refused there and explained here; nothing is ever forced.
//!
//! It also offers cheats that older versions replaced, or put in a folder
//! RetroArch does not read ([`cht_add::lost_cheats`]). They are added only when
//! the player says so, beside what is there, with the same Undo.
//!
//! Reading, adding and undoing run off the UI thread.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use archivefs_core::cheat_finder::cht_add::{self, LostCheats};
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
    /// Asks a core for the name of its cheat folder.
    pub own_name: fn(&Path) -> Result<String, String>,
}

impl Source {
    fn load(&self) -> Loaded {
        let (records, mut warnings) = native_undo::records(&self.data_dir);
        let (offers, notes) = cht_add::lost_cheats(&self.data_dir, &|root, folder| {
            let ours = self.target_root.as_ref().is_ok_and(|now| now == root);
            let core = (self.cores.iter()).find(|(stem, _)| ours && stem == folder)?;
            (self.own_name)(&core.1).ok()
        });
        warnings.extend(notes);
        Loaded {
            records,
            warnings,
            offers,
        }
    }

    /// Adds one offer to the file RetroArch reads, as that file is now.
    fn bring_back(&self, lost: &LostCheats) -> Result<String, String> {
        let (plan, _) = cht_add::bring_back(lost, &self.data_dir, &self.idle)?;
        let mut said = format!("Added: {}.", plan.added.join(", "));
        if !plan.clash.is_empty() {
            said.push_str(&format!(
                " Left out, because you have a different cheat of that name: {}.",
                plan.clash.join(", ")
            ));
        }
        said.push_str(" Everything already in the file was kept. Undo is in the list below.");
        Ok(said)
    }
}

#[derive(Default)]
struct Loaded {
    records: Vec<CheatFileRecord>,
    warnings: Vec<String>,
    offers: Vec<LostCheats>,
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
        own_name: |core| native_export::core_own_name(core, &CurrentExecutableLauncher),
        target_root: target.map(|t| t.cheat_root),
        idle: running_guard::retroarch_idle,
    })
}

#[derive(Default)]
pub(super) struct State {
    shown: Loaded,
    loading: Option<Receiver<Loaded>>,
    /// The offer that waits for its confirmation.
    offer: Option<LostCheats>,
    adding: Option<Receiver<Result<String, String>>>,
    /// What the last addition said.
    added: Option<Result<String, String>>,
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
        if let Some(receiver) = &self.adding {
            let said = match receiver.try_recv() {
                Ok(said) => Some(said),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => {
                    Some(Err("It stopped unexpectedly; check the file.".into()))
                }
            };
            if said.is_some() {
                self.added = said;
                self.adding = None;
                self.loading = None;
                self.ensure_fresh(context, true);
            }
        }
        if let Some(receiver) = &self.loading {
            match receiver.try_recv() {
                Ok(loaded) => {
                    self.shown = loaded;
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
        if self.loading.is_some() || self.is_changing() || !(force || stale) {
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
            let _ = sender.send(source().map(|s| s.load()).unwrap_or_default());
            context.request_repaint();
        });
    }

    pub(super) fn is_loading(&self) -> bool {
        self.loading.is_some()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.shown.records.is_empty()
            && self.shown.warnings.is_empty()
            && self.shown.offers.is_empty()
            && self.added.is_none()
    }

    fn is_changing(&self) -> bool {
        self.undoing.is_some() || self.adding.is_some()
    }

    fn start_bring_back(&mut self, lost: LostCheats, context: &egui::Context) {
        self.added = None;
        let source = self.source();
        let (sender, receiver) = mpsc::channel();
        self.adding = Some(receiver);
        let context = context.clone();
        std::thread::spawn(move || {
            let said = source()
                .ok_or_else(|| "EmuWiz's data folder was not found".to_string())
                .and_then(|s| s.bring_back(&lost));
            let _ = sender.send(said);
            context.request_repaint();
        });
    }

    fn show_offers(&mut self, ui: &mut egui::Ui) {
        match &self.added {
            Some(Ok(said)) => drop(ui.label(said)),
            Some(Err(why)) => {
                ui.colored_label(ui.visuals().warn_fg_color, why);
            }
            None => {}
        }
        let busy = self.is_changing();
        let (mut choose, mut cancel, mut go) = (None, false, None);
        for (index, lost) in self.shown.offers.iter().enumerate() {
            ui.push_id(("lost-cheats", index), |ui| {
                crate::ui::components::card(ui, |ui| {
                    let game = lost.place.file_name.trim_end_matches(".cht");
                    ui.strong(format!("Cheats EmuWiz can bring back · {game}"));
                    ui.label(if lost.misplaced {
                        "An earlier EmuWiz put these in a folder RetroArch does not read, so \
                         they never worked by themselves:"
                    } else {
                        "An earlier EmuWiz replaced this cheat file. These were in it, and \
                         EmuWiz still has them:"
                    });
                    ui.label(format_time(lost.at));
                    for cheat in &lost.cheats {
                        ui.label(format!("• {}", cht_add::named(cheat)));
                    }
                    ui.label(if lost.now.is_empty() {
                        "RetroArch has no cheats for this game now."
                    } else {
                        "In RetroArch for this game now, all kept:"
                    });
                    for cheat in &lost.now {
                        ui.label(format!("• {}", cht_add::named(cheat)));
                    }
                    ui.collapsing("Details", |ui| {
                        ui.monospace(format!("From {}", lost.backup.display()));
                        ui.monospace(format!("To {}", lost.place.path().display()));
                    });
                    if self.offer.as_ref() == Some(lost) {
                        ui.label(
                            "Add them to the cheat file RetroArch reads for this game? Cheats \
                             marked on may start with the game. The cheats in it now stay, and \
                             you can undo this. Close RetroArch first.",
                        );
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(!busy, egui::Button::new("Yes, add them"))
                                .clicked()
                            {
                                go = Some(lost.clone());
                            }
                            cancel |= ui.button("Not now").clicked();
                        });
                    } else if ui
                        .add_enabled(!busy, egui::Button::new("Bring back…"))
                        .clicked()
                    {
                        choose = Some(lost.clone());
                    }
                });
            });
        }
        if choose.is_some() {
            self.offer = choose;
        }
        if cancel || go.is_some() {
            self.offer = None;
        }
        if let Some(lost) = go {
            self.start_bring_back(lost, ui.ctx());
        }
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
                Some(s) => native_undo::undo(&s.data_dir, &run_id, &s.idle),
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
        let busy = self.is_changing();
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
        if busy {
            ui.label(
                "EmuWiz is changing a cheat file. The other buttons work again when it is done.",
            );
        }
        ui.label(
            "Cheats EmuWiz added to RetroArch's cheat files, or switched on or off there. While \
             RetroArch is closed, Undo puts back exactly what was there before. Once you have \
             played and RetroArch has saved the file, it changes back only what EmuWiz did. Your \
             own cheats and changes are never discarded.",
        );
        for warning in &self.shown.warnings {
            ui.weak(warning);
        }
        self.show_offers(ui);
        let mut ask = None;
        let mut cancel = false;
        let mut go = None;
        for record in &self.shown.records {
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
