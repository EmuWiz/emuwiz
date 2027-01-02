//! In the quarantine view: games an older EmuWiz moved aside without passing
//! on their favourites, collections, details and play history. A person may
//! have them shown with the identical copy that stayed, and take it back.
use super::activity::{JobProgress, Settled};
use super::backend::{Command, DuplicateRepairRecord, Event};
use super::job_card::count;
use super::{App, Route, Section, pages::primary};
use crate::ui::theme;
use archivefs_core::dat::rename_apply::model::{EntryState, RenameTransaction};
use archivefs_core::repair::quarantine_handover::{Choice, Earlier, Passed, pass_on, take_back};
use archivefs_core::safe_read::TrustedRoots;
use eframe::egui::{self, RichText};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Sender;

/// Names one copy: its receipt, and where it was.
type Copy = (String, PathBuf);

#[derive(Debug, Default)]
pub(super) struct State {
    found: Vec<Earlier>,
    /// The receipts `found` was read for, or is being read for.
    asked_for: Option<Vec<(String, usize)>>,
    failed: Option<String>,
    ticked: BTreeSet<Copy>,
    /// Which copy, where several are the same.
    heirs: BTreeMap<Copy, PathBuf>,
}

pub(super) enum Work {
    PassOn(Vec<Choice>),
    TakeBack(Vec<Copy>),
}

/// Does `work` (worker thread).
pub(super) fn run(
    id: u64,
    work: &Work,
    sources: &[PathBuf],
    cancel: &AtomicBool,
    answers: &Sender<Event>,
) -> Result<Passed, String> {
    let text = |error: archivefs_core::ArchiveFsError| error.to_string();
    let journals = archivefs_core::dat::rename_apply::journal::default_rename_transaction_dir()
        .map_err(text)?;
    match work {
        Work::TakeBack(copies) => Ok(take_back(&journals, copies)),
        Work::PassOn(choices) => {
            let library = archivefs_core::default_database_path().map_err(text)?;
            let trusted = TrustedRoots::from_paths(sources.to_vec());
            let mut looked_at = |done: usize| {
                let _ = answers.send(Event::Progress {
                    id,
                    progress: JobProgress::new(
                        "Comparing each game with the copy that stayed",
                        "games",
                    )
                    .with_total(choices.len() as u64)
                    .at(done as u64),
                });
            };
            Ok(pass_on(
                &journals,
                &library,
                choices,
                &trusted,
                cancel,
                &mut looked_at,
            ))
        }
    }
}

/// What the quarantined copies of `receipts` still have (worker thread).
pub(super) fn read(receipts: &[RenameTransaction]) -> Result<Vec<Earlier>, String> {
    // Tests never reach the person's own library.
    if cfg!(test) {
        return Ok(Vec::new());
    }
    let text = |error: archivefs_core::ArchiveFsError| error.to_string();
    let journals = archivefs_core::dat::rename_apply::journal::default_rename_transaction_dir()
        .map_err(text)?;
    let library = archivefs_core::default_database_path().map_err(text)?;
    archivefs_core::repair::quarantine_handover::earlier(&journals, &library, receipts)
}

fn names(history: &[DuplicateRepairRecord]) -> Vec<(String, usize)> {
    history
        .iter()
        .map(|record| {
            let aside = record.transaction.entries.iter();
            let aside = aside.filter(|entry| entry.state == EntryState::Applied);
            (record.transaction.transaction_id.clone(), aside.count())
        })
        .filter(|(_, aside)| *aside > 0)
        .collect()
}

fn name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// What the copy still has of its own, in words.
fn has(one: &Earlier, plays: usize) -> String {
    let mut has: Vec<String> = one.collections.clone();
    if one.details {
        has.push("game details".into());
    }
    match plays {
        0 => {}
        1 => has.push("played once".into()),
        n => has.push(format!("played {} times", count(n as u64))),
    }
    if has.is_empty() {
        "no favourite, collection, details or play of its own; its picture, if the other has none"
            .into()
    } else {
        has.join(", ")
    }
}

/// The choices that are ticked and say which copy they go to.
fn chosen(state: &State) -> Vec<Choice> {
    state
        .found
        .iter()
        .filter(|one| one.passed_to.is_none() && one.record.is_some())
        .filter_map(|one| {
            let copy = (one.receipt.clone(), one.was_at.clone());
            let kept = match one.kept.as_slice() {
                [only] => only.clone(),
                several => state
                    .heirs
                    .get(&copy)
                    .filter(|heir| several.contains(heir))?
                    .clone(),
            };
            state.ticked.contains(&copy).then_some(Choice {
                receipt: copy.0,
                was_at: copy.1,
                kept,
            })
        })
        .collect()
}

/// Draws the part, if there is such a game; what to do when that was pressed.
fn show(
    ui: &mut egui::Ui,
    state: &mut State,
    plays: &dyn Fn(i64) -> usize,
    busy: bool,
) -> Option<Work> {
    if let Some(why) = &state.failed {
        ui.colored_label(
            theme::warning(ui),
            format!("EmuWiz could not look for games moved aside by an older version: {why}"),
        );
    }
    if state.found.is_empty() {
        return None;
    }
    let mut work = None;
    let waiting = state.found.iter().filter(|one| one.passed_to.is_none());
    let waiting = waiting.count();
    let title = format!(
        "Favourites and history of games moved by an older EmuWiz ({})",
        count(state.found.len() as u64)
    );
    egui::CollapsingHeader::new(RichText::new(title).strong())
        .id_salt("quarantine-earlier")
        .default_open(waiting > 0)
        .show(ui, |ui| {
            ui.label("An older EmuWiz left these with the copy it moved aside. Tick a game to show its favourites, collections, game details, play history and picture with the identical copy that stayed.");
            ui.label("What the copy that stayed has itself is never replaced, and no play is counted twice. Saves and cheats stay where they are, and no game file is moved. Both files are compared first, and you can undo it here.");
            let choices = chosen(state);
            if waiting > 0 {
                ui.add_enabled_ui(!busy && !choices.is_empty(), |ui| {
                    let label = match choices.len() {
                        0 => "Show with the copy that stayed".to_string(),
                        n => format!("Show with the copy that stayed ({})", count(n as u64)),
                    };
                    if primary(ui, &label) {
                        work = Some(Work::PassOn(choices));
                    }
                });
            }
            let height = ui.spacing().interact_size.y;
            let State { found, ticked, heirs, .. } = state;
            egui::ScrollArea::vertical()
                .id_salt("quarantine-earlier-games")
                .max_height(260.0)
                .min_scrolled_height(120.0)
                .auto_shrink([false, true])
                .show_rows(ui, height, found.len(), |ui, rows| {
                    for one in &found[rows] {
                        let copy = (one.receipt.clone(), one.was_at.clone());
                        ui.push_id((&one.receipt, &one.was_at), |ui| {
                            ui.horizontal(|ui| {
                                if let Some(back) = row(ui, one, copy, ticked, heirs, plays, busy) {
                                    work = Some(Work::TakeBack(vec![back]));
                                }
                            });
                        });
                    }
                });
        });
    work
}

/// One game; the copy when its Undo was pressed.
fn row(
    ui: &mut egui::Ui,
    one: &Earlier,
    copy: Copy,
    ticked: &mut BTreeSet<Copy>,
    heirs: &mut BTreeMap<Copy, PathBuf>,
    plays: &dyn Fn(i64) -> usize,
    busy: bool,
) -> Option<Copy> {
    let was_at = one.was_at.display().to_string();
    if let Some(to) = &one.passed_to {
        let undo = ui.add_enabled(!busy, egui::Button::new("Undo"));
        ui.label(name(&one.was_at)).on_hover_text(was_at);
        ui.label(RichText::new(format!("now shown with {}", name(to))).color(theme::blue::OK))
            .on_hover_text(to.display().to_string());
        return undo.clicked().then_some(copy);
    }
    let can = one.record.is_some() && !one.kept.is_empty();
    let mut on = can && ticked.contains(&copy);
    let tick = ui
        .add_enabled(
            can && !busy,
            egui::Checkbox::new(&mut on, name(&one.was_at)),
        )
        .on_hover_text(&was_at)
        .on_disabled_hover_text(&was_at);
    if tick.changed() {
        if on {
            ticked.insert(copy.clone());
        } else {
            ticked.remove(&copy);
        }
    }
    let muted = theme::muted(ui);
    let quiet = |text: String| RichText::new(text).color(muted);
    let Some(record) = one.record else {
        ui.label(quiet(
            "EmuWiz has no library entry for it any more, so there is nothing to pass on.".into(),
        ));
        return None;
    };
    match one.kept.as_slice() {
        [] => {
            ui.label(quiet(
                "No identical copy is known. Check for duplicates again, then look here.".into(),
            ));
        }
        [only] => {
            ui.label(quiet(format!("to {}", name(only))))
                .on_hover_text(only.display().to_string());
        }
        several => {
            let picked = heirs.get(&copy).filter(|heir| several.contains(heir));
            let text = picked.map_or("Choose the copy".to_string(), |heir| name(heir));
            let mut picked = picked.cloned();
            egui::ComboBox::from_id_salt("heir")
                .selected_text(text)
                .show_ui(ui, |ui| {
                    for heir in several {
                        let text = heir.display().to_string();
                        ui.selectable_value(&mut picked, Some(heir.clone()), text);
                    }
                });
            if let Some(heir) = picked {
                heirs.insert(copy, heir);
            }
        }
    }
    ui.add(egui::Label::new(quiet(has(one, plays(record)))).truncate());
    None
}

/// What was done, in words.
fn told(work: &Work, done: &Result<Passed, String>) -> (String, Settled) {
    let passed = match done {
        Ok(passed) => passed,
        Err(why) => {
            let message = format!("Nothing was changed: {why}");
            return (message.clone(), Settled::Failed(message));
        }
    };
    let games = match passed.done {
        1 => "1 game".to_string(),
        n => format!("{} games", count(n as u64)),
    };
    let mut message = match (work, passed.done) {
        (_, 0) => "Nothing was changed.".to_string(),
        (Work::PassOn(_), _) => {
            format!("{games} now shown with the copy that stayed. You can undo it here.")
        }
        (Work::TakeBack(_), _) => format!("Undone: {games} back as before."),
    };
    for (path, why) in passed.refused.iter().take(3) {
        message.push_str(&format!(" {} was left as it is: {why}.", name(path)));
    }
    if passed.refused.len() > 3 {
        message.push_str(&format!(
            " {} more were left as they are.",
            count(passed.refused.len() as u64 - 3)
        ));
    }
    if passed.stopped {
        message.push_str(" You stopped it; the others are as they were.");
    }
    let settled = match (passed.stopped, passed.refused.is_empty()) {
        (true, _) => Settled::Stopped,
        (false, false) if passed.done == 0 => Settled::Failed(message.clone()),
        _ => Settled::Done,
    };
    (message, settled)
}

impl App {
    pub(super) fn earlier_quarantined(&mut self, ui: &mut egui::Ui, busy: bool) {
        let receipts = names(&self.repair_history);
        let state = &mut self.duplicate_review.quarantine.earlier;
        if state.asked_for.as_ref() != Some(&receipts) {
            state.asked_for = Some(receipts);
            let transactions = self
                .repair_history
                .iter()
                .map(|record| record.transaction.clone())
                .collect();
            let id = self.activity.queue(
                "Looking at games moved aside earlier",
                Route::Section(Section::Duplicates),
                false,
            );
            self.send(id, Command::EarlierQuarantined(transactions));
        }
        let loaded = self.tools.save_continuity.loaded.as_ref();
        let plays = |game: i64| {
            loaded
                .and_then(|loaded| loaded.plays.get(&game))
                .map_or(0, |plays| plays.count)
        };
        let state = &mut self.duplicate_review.quarantine.earlier;
        if let Some(work) = show(ui, state, &plays, busy) {
            self.start_earlier(work);
        }
    }

    fn start_earlier(&mut self, work: Work) {
        let (title, can_stop) = match &work {
            Work::PassOn(_) => ("Passing on favourites and history", true),
            Work::TakeBack(_) => ("Undoing passed on favourites and history", false),
        };
        let route = Route::Section(Section::Duplicates);
        let id = self.activity.queue(title, route, can_stop);
        let cancel = self
            .activity
            .jobs
            .get(&id)
            .and_then(|job| job.cancel.clone())
            .unwrap_or_default();
        self.repair_job = Some(id);
        self.repair_result = None;
        self.send(id, Command::PassOnQuarantined { work, cancel });
    }

    pub(super) fn earlier_quarantined_read(
        &mut self,
        id: u64,
        found: Result<Vec<Earlier>, String>,
    ) {
        let state = &mut self.duplicate_review.quarantine.earlier;
        let (message, settled) = match &found {
            Ok(found) => (format!("{} found", found.len()), Settled::Done),
            Err(why) => (why.clone(), Settled::Failed(why.clone())),
        };
        state.failed = found.as_ref().err().cloned();
        state.found = found.unwrap_or_default();
        self.activity.settle(id, message, settled);
    }

    pub(super) fn quarantined_passed_on(
        &mut self,
        id: u64,
        work: &Work,
        done: Result<Passed, String>,
        context: &egui::Context,
    ) {
        self.repair_job = None;
        let (message, settled) = told(work, &done);
        let changed = done.is_ok_and(|passed| passed.done > 0);
        let state = &mut self.duplicate_review.quarantine.earlier;
        state.ticked.clear();
        // Looked at again, as it is now.
        state.asked_for = None;
        self.repair_result = Some(message.clone());
        self.activity.settle(id, message, settled);
        if changed {
            // Favourites, collections, details and pictures, then the plays.
            self.load(false);
            self.tools.save_continuity.reload(context);
        }
    }
}

#[cfg(test)]
#[path = "quarantine_earlier_tests.rs"]
mod tests;
