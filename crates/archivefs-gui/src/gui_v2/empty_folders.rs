//! "Check for empty folders" on Repair & Recovery: which folders of the game
//! library hold nothing, why the others stay, and a removal with Undo. Opening
//! the page changes nothing and starts nothing. What is empty, what is
//! protected and the removal itself are `archivefs_core::repair::empty_folders`.

use super::{App, Route, Section, collection_reconcile::thousands};
use crate::ui::components::{ActionStyle, StatusTone, action_button, banner, card};
use archivefs_core::repair::empty_folders::{self, EmptyFolder, Found, Outcome, Removal};
use eframe::egui;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

const ROW_HEIGHT: f32 = 26.0;
/// Folders that stay and are named on the page.
const KEPT_NAMED: usize = 200;

enum Answer {
    /// Earlier removals, read when the page opens, so Undo is there at once.
    Remembered(Vec<Removal>),
    Looked(Result<(Found, Vec<Removal>), String>),
    Removed(Result<Outcome, String>, Vec<Removal>),
    Undone(Result<Outcome, String>, Vec<Removal>),
}

struct Job {
    says: &'static str,
    cancel: Arc<AtomicBool>,
    looked_at: Arc<AtomicUsize>,
    receiver: Receiver<Answer>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub(super) struct State {
    /// Library folders, protected folders and records of a test.
    #[cfg(test)]
    pub(super) fixed: Option<(Vec<PathBuf>, Vec<PathBuf>, PathBuf)>,
    job: Option<Job>,
    remembered: bool,
    found: Option<Found>,
    chosen: BTreeSet<PathBuf>,
    confirm: bool,
    removals: Vec<Removal>,
    message: Option<(StatusTone, String)>,
}

/// The library folders, the folders where saves and emulators are kept, and
/// where the records for Undo go.
type Places = (Vec<PathBuf>, Vec<PathBuf>, PathBuf);

fn live_places() -> Result<Places, String> {
    use archivefs_core::dat::rom_organisation::game_rename::RetroArchSaveLocations;
    let journal = archivefs_core::dat::rename_apply::journal::default_rename_transaction_dir()
        .map_err(|error| error.to_string())?;
    let roots = archivefs_core::recovery::storage::library_folders()?;
    let mut protected = RetroArchSaveLocations::discover().directories;
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        protected.extend([".var/app", ".config", ".local/share"].map(|name| home.join(name)));
    }
    Ok((roots, protected, journal))
}

fn folders(count: usize) -> String {
    let word = if count == 1 { "folder" } else { "folders" };
    format!("{} {word}", thousands(count as u64))
}

/// What a removal or an Undo did, with the first reasons for what it left.
fn outcome_words(did: &str, outcome: &Outcome) -> (StatusTone, String) {
    let mut text = format!("{did} {}.", folders(outcome.done.len()));
    if outcome.left.is_empty() {
        return (StatusTone::Success, text);
    }
    text.push_str(&format!(
        " {} left as {}:",
        folders(outcome.left.len()),
        if outcome.left.len() == 1 {
            "it was"
        } else {
            "they were"
        }
    ));
    for (path, why) in outcome.left.iter().take(5) {
        text.push_str(&format!("\n{}: {why}", path.display()));
    }
    if outcome.left.len() > 5 {
        text.push_str(&format!("\nand {} more", outcome.left.len() - 5));
    }
    (StatusTone::Warning, text)
}

impl State {
    fn places(&self) -> impl FnOnce() -> Result<Places, String> + Send + 'static {
        #[cfg(test)]
        let fixed = self.fixed.clone();
        #[cfg(not(test))]
        let fixed: Option<Places> = None;
        move || fixed.map_or_else(live_places, Ok)
    }

    fn start(
        &mut self,
        ctx: &egui::Context,
        says: &'static str,
        work: impl FnOnce(&AtomicBool, &AtomicUsize) -> Answer + Send + 'static,
    ) {
        if self.job.is_some() {
            return;
        }
        self.message = None;
        self.confirm = false;
        let cancel = Arc::new(AtomicBool::new(false));
        let looked_at = Arc::new(AtomicUsize::new(0));
        let (sender, receiver) = mpsc::channel();
        self.job = Some(Job {
            says,
            cancel: cancel.clone(),
            looked_at: looked_at.clone(),
            receiver,
        });
        let ctx = ctx.clone();
        crate::gui_v2::backend::spawn_worker(move || {
            let _ = sender.send(work(&cancel, &looked_at));
            ctx.request_repaint();
        });
    }

    /// Reads what was removed earlier, once. No folder is looked at.
    fn remember(&mut self, ctx: &egui::Context) {
        if std::mem::replace(&mut self.remembered, true) {
            return;
        }
        let places = self.places();
        self.start(ctx, "Reading earlier removals", move |_, _| {
            Answer::Remembered(places().map_or_else(
                |_| Vec::new(),
                |(_, _, journal)| empty_folders::removals(&journal),
            ))
        });
    }

    pub(super) fn look(&mut self, ctx: &egui::Context) {
        let places = self.places();
        self.start(
            ctx,
            "Looking for empty folders",
            move |cancel, looked_at| {
                Answer::Looked(places().map(|(roots, protected, journal)| {
                    let found = empty_folders::find(&roots, &protected, cancel, &|count| {
                        looked_at.store(count, Ordering::Relaxed);
                    });
                    (found, empty_folders::removals(&journal))
                }))
            },
        );
    }

    fn remove(&mut self, ctx: &egui::Context) {
        let Some(found) = &self.found else { return };
        let chosen: Vec<EmptyFolder> = found
            .empty
            .iter()
            .filter(|folder| self.chosen.contains(&folder.path))
            .cloned()
            .collect();
        let places = self.places();
        self.start(
            ctx,
            "Removing the chosen folders",
            move |cancel, _| match places() {
                Ok((_, _, journal)) => Answer::Removed(
                    empty_folders::remove(&journal, &chosen, cancel),
                    empty_folders::removals(&journal),
                ),
                Err(why) => Answer::Removed(Err(why), Vec::new()),
            },
        );
    }

    fn undo(&mut self, ctx: &egui::Context, id: String) {
        let places = self.places();
        self.start(ctx, "Putting the folders back", move |_, _| {
            match places() {
                Ok((_, _, journal)) => Answer::Undone(
                    empty_folders::undo(&journal, &id),
                    empty_folders::removals(&journal),
                ),
                Err(why) => Answer::Undone(Err(why), Vec::new()),
            }
        });
    }

    pub(super) fn poll(&mut self) {
        let Some(job) = &self.job else { return };
        let answer = match job.receiver.try_recv() {
            Ok(answer) => answer,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                self.job = None;
                self.found = None;
                self.message = Some((
                    StatusTone::Blocked,
                    "This stopped unexpectedly. Check again to see how the folders are now.".into(),
                ));
                return;
            }
        };
        self.job = None;
        match answer {
            Answer::Remembered(removals) => self.removals = removals,
            Answer::Looked(Ok((found, removals))) => {
                // A system's own folder may be waiting for its first game.
                self.chosen = found
                    .empty
                    .iter()
                    .filter(|folder| !folder.top_level)
                    .map(|folder| folder.path.clone())
                    .collect();
                self.found = Some(found);
                self.removals = removals;
            }
            Answer::Removed(Ok(outcome), removals) => {
                // One that could not go is no longer known to be empty.
                if let Some(found) = &mut self.found {
                    found.empty.retain(|f| {
                        !outcome.done.contains(&f.path)
                            && !outcome.left.iter().any(|(path, _)| *path == f.path)
                    });
                }
                self.chosen.clear();
                self.removals = removals;
                self.message = Some(outcome_words("Removed", &outcome));
            }
            Answer::Undone(Ok(outcome), removals) => {
                // They are there again: what was found no longer holds.
                self.found = None;
                self.removals = removals;
                self.message = Some(outcome_words("Put back", &outcome));
            }
            Answer::Looked(Err(why))
            | Answer::Removed(Err(why), _)
            | Answer::Undone(Err(why), _) => {
                self.message = Some((StatusTone::Blocked, why));
            }
        }
    }
}

fn kept_list(ui: &mut egui::Ui, kept: &[(PathBuf, empty_folders::KeptBecause)]) {
    if kept.is_empty() {
        return;
    }
    egui::CollapsingHeader::new(format!("{} stay, and why", folders(kept.len())))
        .id_salt("empty_folders_kept")
        .show(ui, |ui| {
            for (path, why) in kept.iter().take(KEPT_NAMED) {
                ui.label(format!("{}: {}", path.display(), why.words()));
            }
            if kept.len() > KEPT_NAMED {
                ui.label(format!("And {} more.", kept.len() - KEPT_NAMED));
            }
        });
}

fn choose_list(ui: &mut egui::Ui, empty: &[EmptyFolder], chosen: &mut BTreeSet<PathBuf>) {
    ui.horizontal_wrapped(|ui| {
        if ui.button("Choose all").clicked() {
            *chosen = empty.iter().map(|folder| folder.path.clone()).collect();
        }
        if ui.button("Choose none").clicked() {
            chosen.clear();
        }
    });
    egui::ScrollArea::vertical()
        .id_salt("empty_folders_list")
        .max_height(360.0)
        .auto_shrink([false, true])
        .show_rows(ui, ROW_HEIGHT, empty.len(), |ui, rows| {
            for folder in &empty[rows] {
                let mut ticked = chosen.contains(&folder.path);
                let mut text = folder.path.display().to_string();
                if folder.top_level {
                    text.push_str("  (perhaps a system's folder waiting for its first game)");
                }
                if ui.checkbox(&mut ticked, text).changed() {
                    if ticked {
                        chosen.insert(folder.path.clone());
                    } else {
                        chosen.remove(&folder.path);
                    }
                }
            }
        });
}

/// The newest removal that can still be undone.
fn last_removal(removals: &[Removal]) -> Option<&Removal> {
    removals.iter().find(|removal| !removal.undone)
}

pub(super) fn show(ui: &mut egui::Ui, state: &mut State) {
    state.remember(ui.ctx());
    state.poll();
    ui.label("Finds folders in your game library with nothing in them. Checking changes nothing. You choose which ones go, and one Undo puts them back.");
    let idle = state.job.is_none();
    ui.horizontal_wrapped(|ui| {
        let label = if state.found.is_some() {
            "Check again"
        } else {
            "Check for empty folders"
        };
        if action_button(ui, label, ActionStyle::Primary, idle).clicked() {
            state.look(ui.ctx());
        }
        if let Some(job) = &state.job {
            if action_button(ui, "Stop", ActionStyle::Secondary, true).clicked() {
                job.cancel.store(true, Ordering::Relaxed);
            }
            ui.spinner();
            ui.label(match job.looked_at.load(Ordering::Relaxed) {
                0 => job.says.to_string(),
                count => format!("{}: {} looked at", job.says, folders(count)),
            });
            ui.ctx().request_repaint_after(Duration::from_millis(200));
        }
    });
    if let Some((tone, message)) = &state.message {
        banner(ui, "Empty folders", message, *tone);
    }
    let undo = last_removal(&state.removals).map(|r| (r.id.clone(), r.folders.len()));
    if let Some((id, count)) = undo {
        ui.horizontal_wrapped(|ui| {
            ui.label(format!("Last removal: {}.", folders(count)));
            let idle = state.job.is_none();
            if action_button(ui, "Undo this removal", ActionStyle::Secondary, idle).clicked() {
                state.undo(ui.ctx(), id);
            }
        });
    }
    let mut remove = false;
    if let Some(found) = &state.found {
        card(ui, |ui| {
            if found.stopped {
                ui.label("Stopped before the end: there may be more.");
            }
            if found.empty.is_empty() {
                ui.strong("No empty folders to remove.");
            } else {
                ui.strong(format!(
                    "{} with nothing in {}",
                    folders(found.empty.len()),
                    if found.empty.len() == 1 { "it" } else { "them" }
                ));
                choose_list(ui, &found.empty, &mut state.chosen);
                let count = state.chosen.len();
                if state.confirm && idle && count > 0 {
                    ui.label(format!(
                        "Remove {}? EmuWiz checks again that nothing is inside.",
                        folders(count)
                    ));
                    ui.horizontal(|ui| {
                        let yes = format!("Yes, remove {}", folders(count));
                        remove = action_button(ui, yes, ActionStyle::Primary, true).clicked();
                        if ui.button("Cancel").clicked() {
                            state.confirm = false;
                        }
                    });
                } else {
                    let label = format!("Remove {}", folders(count));
                    if action_button(ui, label, ActionStyle::Secondary, idle && count > 0).clicked()
                    {
                        state.confirm = true;
                    }
                }
            }
            kept_list(ui, &found.kept);
        });
    }
    if remove {
        state.remove(ui.ctx());
    }
}

impl App {
    pub(super) fn empty_folders_page(&mut self, ui: &mut egui::Ui) {
        ui.heading("Check for empty folders");
        if ui.button("Back to Repair & Recovery").clicked() {
            self.go(Route::Section(Section::ProblemsRepair));
        }
        egui::ScrollArea::vertical()
            .id_salt("empty_folders_page")
            .show(ui, |ui| show(ui, &mut self.empty_folders));
    }

    /// The same check, offered where a person tidies the library.
    pub(super) fn empty_folders_link(&mut self, ui: &mut egui::Ui) {
        if ui
            .button("Check for empty folders")
            .on_hover_text(
                "Finds folders with nothing in them. Nothing is removed until you choose it.",
            )
            .clicked()
        {
            self.go(Route::EmptyFolders);
        }
    }
}

#[cfg(test)]
#[path = "empty_folders_tests.rs"]
mod tests;
