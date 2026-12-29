//! Several ready duplicate groups in one go: one list of every move, one
//! confirmation, then each group through the same proof and the same
//! recoverable quarantine as a single one, with its own receipt. A group that
//! no longer passes is left alone and named; a move that stops part way ends
//! the run. Stop takes effect between groups, never inside one.
use super::activity::{JobProgress, Settled};
use super::backend::{
    Command, DuplicateRepairRecord, Event, NotMoved, move_proven_group, prove_duplicate_group_now,
    trusted_root_for,
};
use super::duplicate_undo::needs_restore;
use super::duplicates_page::Published;
use super::library::Library;
use super::quarantine_confirm::{NOTHING_DELETED, UNDO_NOT_PROMISED};
use super::quarantine_outcome::classify;
use super::{App, Route, Section};
use crate::ui::components::{ActionStyle, action_button};
use crate::ui::theme;
use archivefs_core::repair::ExactDuplicateGroup;
use archivefs_core::safe_read::TrustedRoots;
use eframe::egui::{self, RichText};
use std::collections::{BTreeSet, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;

// --- the worker --------------------------------------------------------------

/// What every group is judged against.
pub(super) struct Ground<'a> {
    pub library: &'a Library,
    pub matched: &'a [PathBuf],
    pub sources: &'a [PathBuf],
    pub journal_dir: &'a Path,
    pub published: &'a dyn Fn() -> Published,
}

#[derive(Debug, Default)]
pub(super) struct Outcome {
    /// One receipt per group that was moved, or stopped part way.
    pub records: Vec<DuplicateRepairRecord>,
    /// Every copy of each group that was looked at.
    pub looked_at: HashSet<PathBuf>,
    /// Groups left exactly as they were: the copy kept, and why.
    pub refused: Vec<(PathBuf, String)>,
    pub not_reached: usize,
    /// Why the run ended early. `None` when the person pressed Stop.
    pub failed: Option<String>,
    pub stopped: bool,
}

pub(super) fn apply(
    id: u64,
    groups: Vec<ExactDuplicateGroup>,
    ground: &Ground<'_>,
    cancel: &AtomicBool,
    answers: &Sender<Event>,
) -> Result<Outcome, String> {
    std::fs::create_dir_all(ground.journal_dir)
        .map_err(|error| format!("Could not prepare repair history: {error}"))?;
    // Read once more now, so a save made a moment ago counts. When it cannot be
    // read, every group is refused below with that reason.
    if let Err(why) = super::duplicates_page::save_places(true) {
        log::warn!("the save folders could not be read before moving duplicates: {why}");
    }
    let total = groups.len();
    let mut outcome = Outcome::default();
    for (done, group) in groups.into_iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            outcome.stopped = true;
        }
        if outcome.stopped || outcome.failed.is_some() {
            outcome.not_reached = total - done;
            break;
        }
        let _ = answers.send(Event::Progress {
            id,
            progress: JobProgress::new("Checking and moving duplicate groups", "groups")
                .with_total(total as u64)
                .at(done as u64),
        });
        match one(id, &group, ground, cancel, answers) {
            Ok(record) => {
                if !classify(&record.transaction, false).is_complete() {
                    outcome.failed = Some(classify(&record.transaction, false).message());
                }
                outcome.records.push(record);
            }
            // Reading was interrupted by Stop: this group was not touched.
            Err(NotMoved::Refused(_)) if cancel.load(Ordering::Relaxed) => {
                outcome.stopped = true;
                outcome.not_reached = total - done;
                break;
            }
            Err(NotMoved::Refused(why)) => {
                let kept = group.recommendation.retained_path();
                outcome.refused.push((
                    kept.or(group.members.first().map(|member| member.path.as_path()))
                        .unwrap_or(Path::new(""))
                        .to_path_buf(),
                    why,
                ));
            }
            Err(NotMoved::Uncertain(why)) => outcome.failed = Some(why),
        }
        outcome
            .looked_at
            .extend(group.members.into_iter().map(|member| member.path));
    }
    Ok(outcome)
}

fn one(
    id: u64,
    group: &ExactDuplicateGroup,
    ground: &Ground<'_>,
    cancel: &AtomicBool,
    answers: &Sender<Event>,
) -> Result<DuplicateRepairRecord, NotMoved> {
    let retained = group
        .recommendation
        .retained_path()
        .ok_or_else(|| NotMoved::Refused("no copy is chosen to stay".into()))?;
    if let Some(emulators) = group
        .members
        .iter()
        .find_map(|member| member.saves_unchecked.as_ref())
    {
        return Err(NotMoved::Refused(format!(
            "EmuWiz could not check its saves: {emulators}"
        )));
    }
    let trusted_root = trusted_root_for(retained, ground.sources).map_err(NotMoved::Refused)?;
    let trusted = TrustedRoots::from_paths(ground.sources.to_vec());
    let proposals = prove_duplicate_group_now(
        group,
        &trusted_root,
        ground.library,
        ground.matched,
        &trusted,
        Some(cancel),
        ground.published,
    )
    .map_err(NotMoved::Refused)?;
    move_proven_group(
        id,
        &proposals,
        retained,
        &trusted_root,
        ground.journal_dir,
        trusted,
        cancel,
        &AtomicBool::new(false),
        answers,
    )
}

// --- the selection and its confirmation --------------------------------------

#[derive(Debug)]
struct Review {
    groups: Vec<ExactDuplicateGroup>,
    matched: Arc<Vec<PathBuf>>,
    /// (moves, path): the kept copy, then each copy that moves.
    lines: Vec<(bool, String)>,
    files: usize,
    bytes: u64,
}

#[derive(Debug, Default)]
pub(super) struct State {
    ticked: BTreeSet<String>,
    review: Option<Review>,
    /// Receipts of the last run, to put the whole selection back.
    receipts: Vec<String>,
    putting_back: VecDeque<String>,
    trying: Option<String>,
    refused: Vec<(PathBuf, String)>,
}

impl State {
    pub(super) fn has(&self, sha256: &str) -> bool {
        self.ticked.contains(sha256)
    }
    pub(super) fn tick(&mut self, sha256: String, on: bool) {
        if on {
            self.ticked.insert(sha256);
        } else {
            self.ticked.remove(&sha256);
        }
    }
    pub(super) fn tick_all(&mut self, groups: Vec<String>) {
        self.ticked.extend(groups);
    }
    pub(super) fn clear(&mut self) {
        self.ticked.clear();
    }
    pub(super) fn confirming(&self) -> bool {
        self.review.is_some()
    }
    pub(super) fn cancel(&mut self, context: &egui::Context) {
        self.review = None;
        context.data_mut(|data| data.remove::<bool>(opened()));
    }
    pub(super) fn open(&mut self, groups: Vec<ExactDuplicateGroup>, matched: Arc<Vec<PathBuf>>) {
        let mut lines = Vec::new();
        let (mut files, mut bytes) = (0, 0);
        for group in &groups {
            let Some(kept) = group.recommendation.retained_path() else {
                continue;
            };
            lines.push((false, kept.display().to_string()));
            for path in &group.redundant_paths {
                lines.push((true, path.display().to_string()));
                files += 1;
                bytes += group.size_bytes;
            }
        }
        self.review = (files > 0).then_some(Review {
            groups,
            matched,
            lines,
            files,
            bytes,
        });
    }
}

fn opened() -> egui::Id {
    egui::Id::new("v2_duplicates_bulk_opened")
}

impl App {
    /// The confirmation while it is open, and the result of the last run.
    pub(super) fn duplicates_bulk_parts(&mut self, ui: &mut egui::Ui) {
        if let Some(answer) = self
            .duplicate_review
            .bulk
            .review
            .as_ref()
            .and_then(|review| confirm(ui.ctx(), review))
        {
            let review = self.duplicate_review.bulk.review.take();
            self.duplicate_review.bulk.cancel(ui.ctx());
            if let (true, Some(review)) = (answer, review) {
                self.start_duplicate_groups(review);
            }
        }
        let bulk = &self.duplicate_review.bulk;
        if !bulk.refused.is_empty() {
            ui.collapsing(
                format!("{} group(s) were left alone: why", bulk.refused.len()),
                |ui| {
                    for (path, why) in &bulk.refused {
                        ui.label(format!("{}: {why}", path.display()));
                    }
                },
            );
        }
        let aside = self
            .repair_history
            .iter()
            .filter(|record| bulk.receipts.contains(&record.transaction.transaction_id))
            .filter(|record| record.transaction.entries.iter().any(needs_restore))
            .count();
        if aside > 0 {
            if ui
                .add_enabled(
                    self.undo_job.is_none() && self.repair_job.is_none(),
                    egui::Button::new(format!("Put the last selection back ({aside} groups)")),
                )
                .on_hover_text("Undoes each of those moves, one after another")
                .clicked()
            {
                let bulk = &mut self.duplicate_review.bulk;
                bulk.trying = None;
                bulk.putting_back = bulk.receipts.iter().cloned().collect();
                self.put_back_next();
            }
        }
    }

    fn start_duplicate_groups(&mut self, review: Review) {
        if self.repair_job.is_some() {
            return;
        }
        if self.load_job.is_some() {
            self.repair_result =
                Some("Nothing was moved: your library is being read. Try again after.".into());
            return;
        }
        let id = self.activity.queue(
            "Moving the approved duplicates to quarantine",
            Route::Section(Section::Duplicates),
            true,
        );
        let cancel = self
            .activity
            .jobs
            .get(&id)
            .and_then(|job| job.cancel.clone())
            .unwrap_or_default();
        self.repair_job = Some(id);
        self.repair_result = None;
        self.duplicate_review.bulk.refused.clear();
        self.send(
            id,
            Command::ApplyDuplicateGroups {
                groups: review.groups,
                library: self.library.clone(),
                matched: review.matched,
                cancel,
            },
        );
    }

    pub(super) fn duplicate_groups_applied(&mut self, id: u64, outcome: Outcome) {
        self.repair_job = None;
        let complete =
            |record: &DuplicateRepairRecord| classify(&record.transaction, false).is_complete();
        let moved: Vec<_> = outcome.records.iter().filter(|r| complete(r)).collect();
        let files: usize = moved.iter().map(|r| r.transaction.applied_count()).sum();
        let mut message = match moved.len() {
            0 => "Nothing was moved.".to_string(),
            groups => format!(
                "Moved {files} file(s) of {groups} group(s) to EmuWiz quarantine. Nothing was deleted and no space is freed yet."
            ),
        };
        if !outcome.refused.is_empty() {
            message.push_str(&format!(
                " {} group(s) no longer passed the check and were left alone.",
                outcome.refused.len()
            ));
        }
        if let Some(why) = &outcome.failed {
            message.push_str(&format!(" Then it stopped: {why}"));
        } else if outcome.stopped {
            message.push_str(" You stopped it.");
        }
        if outcome.not_reached > 0 {
            message.push_str(&format!(
                " {} group(s) were not reached and not touched.",
                outcome.not_reached
            ));
        }
        // The rule of a single move: results a move made stale are never
        // offered again, and after anything uncertain none of them are.
        let mut touched = outcome.looked_at;
        for entry in outcome.records.iter().flat_map(|r| &r.transaction.entries) {
            touched.insert(entry.source_path.clone());
            touched.insert(entry.destination_path.clone());
        }
        let report = self.duplicate_report.take();
        self.forget_duplicate_results();
        if outcome.failed.is_none() {
            self.duplicate_report = report.and_then(|r| r.without_groups_holding(&touched));
        }
        let bulk = &mut self.duplicate_review.bulk;
        bulk.ticked.clear();
        bulk.refused = outcome.refused;
        if !outcome.records.is_empty() {
            bulk.receipts = outcome
                .records
                .iter()
                .map(|record| record.transaction.transaction_id.clone())
                .collect();
        }
        self.repair_history.extend(outcome.records);
        self.repair_result = Some(message.clone());
        let settled = match outcome.failed {
            Some(_) => Settled::Failed(message.clone()),
            None if outcome.stopped => Settled::Stopped,
            None => Settled::Done,
        };
        self.activity.settle(id, message, settled);
    }

    /// The next receipt of a selection being put back. One that did not come
    /// back whole ends it: its own message stays, and History has the rest.
    pub(super) fn put_back_next(&mut self) {
        if self.undo_job.is_some() {
            return;
        }
        let still_aside = |app: &Self, id: &str| {
            app.repair_history.iter().any(|record| {
                record.transaction.transaction_id == id
                    && record.transaction.entries.iter().any(needs_restore)
            })
        };
        let tried = self.duplicate_review.bulk.trying.take();
        if tried.is_some_and(|id| still_aside(self, &id)) {
            self.duplicate_review.bulk.putting_back.clear();
            return;
        }
        while let Some(next) = self.duplicate_review.bulk.putting_back.pop_front() {
            if still_aside(self, &next) {
                self.undo_history_entry(&next);
                self.duplicate_review.bulk.trying = Some(next);
                return;
            }
        }
    }
}

/// `Some(true)` moves, `Some(false)` closes. Cancel comes first and has the
/// focus, as in the confirmation of one group.
fn confirm(context: &egui::Context, review: &Review) -> Option<bool> {
    let mut answer = None;
    let modal = egui::Modal::new(egui::Id::new("v2_duplicates_bulk"))
        .backdrop_color(egui::Color32::from_rgba_unmultiplied(5, 10, 22, 188))
        .show(context, |ui| {
            ui.set_max_width(760.0);
            ui.label(theme::section_title(format!(
                "Move {} copies of {} groups to quarantine?",
                review.files,
                review.groups.len()
            )));
            ui.label(format!(
                "{} in all. Identical copies only; one copy of each group stays where it is.",
                super::equivalent_duplicates::bytes(review.bytes)
            ));
            let height = ui.text_style_height(&egui::TextStyle::Body);
            egui::ScrollArea::both()
                .max_height(320.0)
                .auto_shrink([false, true])
                .show_rows(ui, height, review.lines.len(), |ui, rows| {
                    for (moves, path) in &review.lines[rows] {
                        let (word, colour) = if *moves {
                            ("MOVE", theme::blue::ACCENT)
                        } else {
                            ("KEEP", theme::blue::OK)
                        };
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(word).strong().color(colour));
                            ui.add(egui::Label::new(path).extend());
                        });
                    }
                });
            ui.label(NOTHING_DELETED);
            ui.label(super::duplicates_page::SAVES_CHECKED);
            ui.label("A group that no longer passes the check is left alone; the others still move. The quarantine is on the same disk, so no space is freed yet.");
            ui.label(UNDO_NOT_PROMISED);
            ui.horizontal(|ui| {
                let cancel = ui.button("Cancel");
                if !ui
                    .ctx()
                    .data(|data| data.get_temp::<bool>(opened()).unwrap_or(false))
                {
                    cancel.request_focus();
                    ui.ctx().data_mut(|data| data.insert_temp(opened(), true));
                }
                if cancel.clicked() {
                    answer = Some(false);
                }
                let label = format!("Move {} files to quarantine", review.files);
                if action_button(ui, label, ActionStyle::Primary, true).clicked() {
                    answer = Some(true);
                }
            });
        });
    if answer.is_none() && modal.should_close() {
        answer = Some(false);
    }
    answer
}
