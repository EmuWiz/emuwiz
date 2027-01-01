//! Several ready duplicate groups in one go: one list of every move, one
//! confirmation, then each group through the same proof and the same
//! recoverable quarantine as a single one. Groups share receipts, and one
//! reading of what the library depends on, so a thousand take minutes. A group
//! that no longer passes is left alone and named; a move that stops part way
//! ends the run. Stop takes effect between receipts, never inside one.
use super::activity::{JobProgress, Settled};
use super::backend::{
    Command, DuplicateRepairRecord, Event, NotMoved, move_proven_batch, trusted_root_for,
};
use super::duplicate_undo::needs_restore;
use super::duplicates_page::Published;
use super::library::{Game, Library};
use super::quarantine_confirm::UNDO_WHEN;
use super::quarantine_outcome::classify;
use super::{App, Route, Section};
use crate::ui::components::{ActionStyle, action_button};
use crate::ui::theme;
use archivefs_core::dat::rename_apply::model::{EntryState, RenameTransaction};
use archivefs_core::repair::front_end_lists::FrontEndLists;
use archivefs_core::repair::{
    DuplicateHashCache, ExactDuplicateGroup, RepairProposal, Surroundings,
    build_exact_duplicate_group_proposals_among, quarantine_run_of,
};
use archivefs_core::safe_read::TrustedRoots;
use eframe::egui::{self, RichText};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

// --- the worker --------------------------------------------------------------

/// What every group is judged against.
pub(super) struct Ground<'a> {
    pub library: &'a Library,
    pub matched: &'a [PathBuf],
    pub sources: &'a [PathBuf],
    /// Marks every receipt of this selection.
    pub run: &'a str,
    pub journal_dir: &'a Path,
    pub published: &'a dyn Fn() -> Published,
}

/// One receipt holds at most this much: each move writes its receipt anew, so
/// a larger one is slow, and Stop waits for the receipt being moved.
const RECEIPT_FILES: usize = 100;
const RECEIPT_BYTES: u64 = 1 << 30;

#[derive(Debug, Default)]
pub(super) struct Outcome {
    /// The receipts of what was moved, or stopped part way; each holds the
    /// copies of several groups.
    pub records: Vec<DuplicateRepairRecord>,
    /// Groups of which every extra copy is in quarantine now.
    pub groups_moved: usize,
    /// Every copy of each group that was looked at.
    pub looked_at: HashSet<PathBuf>,
    /// Groups left exactly as they were: the copy kept, and why.
    pub refused: Vec<(PathBuf, String)>,
    pub not_reached: usize,
    /// Why the run ended early. `None` when the person pressed Stop.
    pub failed: Option<String>,
    pub stopped: bool,
}

/// What the whole library says about the copies. Reading it looks at every
/// game file and every record of a rename, so the groups of a run share one
/// reading, made anew when it is a minute old (or, where it takes long, four
/// times as old as it took). The copies themselves are read for each group.
struct Around {
    surroundings: Surroundings,
    published: Published,
    /// The front ends' lists that name these copies.
    lists: FrontEndLists,
    read: Instant,
    took: Duration,
}

impl Around {
    fn read(
        ground: &Ground<'_>,
        library: &[PathBuf],
        nearby: &[PathBuf],
        copies: &BTreeSet<PathBuf>,
        cancel: &AtomicBool,
    ) -> Option<Self> {
        let read = Instant::now();
        let surroundings = Surroundings::read(library, nearby, Some(cancel))?;
        let published = (ground.published)();
        Some(Self {
            surroundings,
            published,
            lists: super::duplicates_page::front_end_lists(copies),
            read,
            took: read.elapsed(),
        })
    }
    fn is_old(&self) -> bool {
        self.read.elapsed() > Duration::from_secs(60).max(self.took * 5)
    }
}

/// A name for one approved selection that no other has.
pub(super) fn new_run() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    format!("{}-{}", now.as_nanos(), std::process::id())
}

/// The receipts of `run` with files still in quarantine, oldest first.
pub(super) fn still_aside<'a>(
    history: &'a [DuplicateRepairRecord],
    run: &str,
) -> Vec<&'a RenameTransaction> {
    let mut receipts: Vec<_> = history
        .iter()
        .map(|record| &record.transaction)
        .filter(|one| quarantine_run_of(one) == Some(run) && one.entries.iter().any(needs_restore))
        .collect();
    receipts.sort_by_key(|one| (one.created_at_unix, &one.transaction_id));
    receipts
}

/// How many of the files asked for are still in quarantine.
fn still_to_put_back(history: &[DuplicateRepairRecord], (receipt, only): &PutBack) -> usize {
    history
        .iter()
        .filter(|record| record.transaction.transaction_id == *receipt)
        .flat_map(|record| &record.transaction.entries)
        .filter(|entry| needs_restore(entry))
        .filter(|entry| {
            only.as_ref()
                .is_none_or(|only| only.contains(&entry.destination_path))
        })
        .count()
}

/// The newest selection that has files in quarantine; also after a restart.
pub(super) fn last_selection(history: &[DuplicateRepairRecord]) -> Option<&str> {
    history
        .iter()
        .map(|record| &record.transaction)
        .filter(|one| one.entries.iter().any(needs_restore))
        .filter_map(|one| Some((one.created_at_unix, quarantine_run_of(one)?)))
        .max()
        .map(|(_, run)| run)
}

/// A group proven now, waiting for the receipt it moves with.
struct Proven {
    group: ExactDuplicateGroup,
    root: PathBuf,
    proposals: Vec<RepairProposal>,
}

fn kept_of(group: &ExactDuplicateGroup) -> PathBuf {
    group
        .recommendation
        .retained_path()
        .or(group.members.first().map(|member| member.path.as_path()))
        .unwrap_or(Path::new(""))
        .to_path_buf()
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
    let stopped = || cancel.load(Ordering::Relaxed);
    let total = groups.len();
    let mut outcome = Outcome::default();
    let tell = |phase: &str, done: usize| {
        let _ = answers.send(Event::Progress {
            id,
            progress: JobProgress::new(phase, "groups")
                .with_total(total as u64)
                .at(done as u64),
        });
    };
    let games: HashMap<&Path, &Game> = ground
        .library
        .games
        .iter()
        .map(|game| (game.archive.absolute_path.as_path(), game))
        .collect();
    let library: Vec<PathBuf> = games.keys().map(|path| path.to_path_buf()).collect();
    let mut nearby = ground.matched.to_vec();
    nearby.extend(
        groups
            .iter()
            .flat_map(|group| group.members.iter().map(|member| member.path.clone())),
    );
    let copies: BTreeSet<PathBuf> = groups
        .iter()
        .flat_map(|group| group.members.iter().map(|member| member.path.clone()))
        .collect();
    let trusted = TrustedRoots::from_paths(ground.sources.to_vec());
    // Read once more now, so a save made a moment ago counts. When it cannot be
    // read, every group is refused below with that reason.
    if let Err(why) = super::duplicates_page::save_places(true) {
        log::warn!("the save folders could not be read before moving duplicates: {why}");
    }
    let mut around: Option<Around> = None;
    let mut waiting: Vec<Proven> = Vec::new();
    let mut groups = groups.into_iter().enumerate();
    loop {
        let next = groups.next();
        let full = {
            let files: usize = waiting.iter().map(|one| one.proposals.len()).sum();
            let bytes: u64 = waiting
                .iter()
                .map(|one| one.group.size_bytes * one.proposals.len() as u64)
                .sum();
            files >= RECEIPT_FILES || bytes >= RECEIPT_BYTES
        };
        if !waiting.is_empty() && (next.is_none() || full) {
            let batch = std::mem::take(&mut waiting);
            move_batch(id, batch, ground, &trusted, cancel, answers, &mut outcome);
        }
        let Some((done, group)) = next else { break };
        if stopped() {
            outcome.stopped = true;
        }
        if outcome.stopped || outcome.failed.is_some() {
            outcome.not_reached += 1 + groups.len() + waiting.len();
            waiting.clear();
            break;
        }
        if around.as_ref().is_none_or(Around::is_old) {
            tell("Reading what your other files depend on", done);
            around = Around::read(ground, &library, &nearby, &copies, cancel);
        }
        tell("Checking and moving duplicate groups", done);
        let proven = match &around {
            Some(around) => prove(&group, around, &games, ground.sources, &trusted, cancel),
            None => Err("stopped before anything was moved".into()),
        };
        match proven {
            Ok((root, proposals)) => {
                if waiting.first().is_some_and(|first| first.root != root) {
                    let batch = std::mem::take(&mut waiting);
                    move_batch(id, batch, ground, &trusted, cancel, answers, &mut outcome);
                }
                if outcome.stopped || outcome.failed.is_some() {
                    outcome.not_reached += 1 + groups.len();
                    break;
                }
                waiting.push(Proven {
                    group,
                    root,
                    proposals,
                });
            }
            Err(_) if stopped() => {
                outcome.stopped = true;
                outcome.not_reached += 1 + groups.len() + waiting.len();
                waiting.clear();
                break;
            }
            Err(why) => {
                outcome.refused.push((kept_of(&group), why));
                outcome
                    .looked_at
                    .extend(group.members.into_iter().map(|member| member.path));
            }
        }
    }
    Ok(outcome)
}

/// Proves one group from disk as it is now: every copy read in full, still
/// listed, not needed where it is, and no save kept by its name.
fn prove(
    group: &ExactDuplicateGroup,
    around: &Around,
    games: &HashMap<&Path, &Game>,
    sources: &[PathBuf],
    trusted: &TrustedRoots,
    cancel: &AtomicBool,
) -> Result<(PathBuf, Vec<RepairProposal>), String> {
    let retained = group
        .recommendation
        .retained_path()
        .ok_or("no copy is chosen to stay")?;
    if let Some(emulators) = group
        .members
        .iter()
        .find_map(|member| member.saves_unchecked.as_ref())
    {
        return Err(format!("EmuWiz could not check its saves: {emulators}"));
    }
    let root = trusted_root_for(retained, sources)?;
    if let Some(why) =
        super::duplicates_page::library_refusal_by(group, |path| games.get(path).copied())
    {
        return Err(why);
    }
    let published = around.published.as_ref().map_err(|why| {
        format!("EmuWiz cannot tell which files your published libraries use: {why}")
    })?;
    if let Some(path) = group
        .redundant_paths
        .iter()
        .find(|path| published.contains(*path))
    {
        return Err(format!(
            "'{}' is now used by a published library, so it is not moved",
            path.display()
        ));
    }
    let proposals = build_exact_duplicate_group_proposals_among(
        group,
        &root,
        &around.surroundings,
        &mut DuplicateHashCache::new(),
        trusted,
        Some(cancel),
    )?;
    if let Some(why) = super::duplicates_page::saves_refusal(group)
        .or_else(|| super::duplicates_page::list_refusal(group, &around.lists))
    {
        return Err(why);
    }
    Ok((root, proposals))
}

/// Moves the groups of one receipt. When one of them no longer passes, nothing
/// of the receipt has moved, and each group is tried by itself.
fn move_batch(
    id: u64,
    batch: Vec<Proven>,
    ground: &Ground<'_>,
    trusted: &TrustedRoots,
    cancel: &AtomicBool,
    answers: &Sender<Event>,
    outcome: &mut Outcome,
) {
    if outcome.stopped || outcome.failed.is_some() {
        outcome.not_reached += batch.len();
        return;
    }
    let Some(root) = batch.first().map(|one| one.root.clone()) else {
        return;
    };
    let proposals: Vec<RepairProposal> = batch
        .iter()
        .flat_map(|one| one.proposals.iter().cloned())
        .collect();
    let moved = move_proven_batch(
        id,
        ground.run,
        &proposals,
        &root,
        ground.journal_dir,
        trusted.clone(),
        cancel,
        answers,
    );
    match moved {
        Err(NotMoved::Refused(_)) if cancel.load(Ordering::Relaxed) => {
            outcome.stopped = true;
            outcome.not_reached += batch.len();
            return;
        }
        Err(NotMoved::Refused(_)) if batch.len() > 1 => {
            for one in batch {
                move_batch(id, vec![one], ground, trusted, cancel, answers, outcome);
            }
            return;
        }
        Err(NotMoved::Refused(why)) => outcome
            .refused
            .extend(batch.iter().map(|one| (kept_of(&one.group), why.clone()))),
        Err(NotMoved::Uncertain(why)) => outcome.failed = Some(why),
        Ok(record) => {
            let aside: HashSet<&Path> = record
                .transaction
                .entries
                .iter()
                .filter(|entry| entry.state == EntryState::Applied)
                .map(|entry| entry.source_path.as_path())
                .collect();
            outcome.groups_moved += batch
                .iter()
                .filter(|one| {
                    one.proposals
                        .iter()
                        .all(|proposal| aside.contains(proposal.source_path.as_path()))
                })
                .count();
            let told = classify(&record.transaction, false);
            if !told.is_complete() {
                outcome.failed = Some(told.message());
            }
            outcome.records.push(record);
        }
    }
    outcome.looked_at.extend(
        batch
            .into_iter()
            .flat_map(|one| one.group.members)
            .map(|member| member.path),
    );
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
    /// The game lists that still name files that move.
    lists: Vec<String>,
}

/// A receipt, and the files of it to put back when not all of them.
pub(super) type PutBack = (String, Option<BTreeSet<PathBuf>>);

#[derive(Debug, Default)]
pub(super) struct State {
    ticked: BTreeSet<String>,
    review: Option<Review>,
    /// The receipts of a selection being put back, and its files in all.
    putting_back: VecDeque<PutBack>,
    putting_back_files: usize,
    trying: Option<PutBack>,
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
    pub(super) fn forget_refused(&mut self) {
        self.refused.clear();
    }
    pub(super) fn set_refused(&mut self, refused: Vec<(PathBuf, String)>) {
        self.refused = refused;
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
        let lists = super::duplicates_page::lists_left_behind(&groups);
        self.review = (files > 0).then_some(Review {
            lists,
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
                format!("{} were left alone: why", bulk.refused.len()),
                |ui| {
                    for (path, why) in &bulk.refused {
                        ui.label(format!("{}: {why}", path.display()));
                    }
                },
            );
        }
        let last = last_selection(&self.repair_history).map(str::to_owned);
        let aside = last.as_ref().map_or(0, |run| {
            still_aside(&self.repair_history, run)
                .iter()
                .flat_map(|receipt| &receipt.entries)
                .filter(|entry| needs_restore(entry))
                .count()
        });
        if let Some(run) = last
            && aside > 0
            && ui
                .add_enabled(
                    self.undo_job.is_none() && self.repair_job.is_none(),
                    egui::Button::new(format!("Put the last selection back ({aside} files)")),
                )
                .on_hover_text("Puts every file of the last bulk move back where it was")
                .clicked()
        {
            self.put_selection_back(&run);
        }
    }

    /// Undo of one quarantine receipt; of the whole selection when it was
    /// part of one.
    pub(super) fn undo_quarantine(&mut self, receipt: &str) {
        let run = self
            .repair_history
            .iter()
            .find(|record| record.transaction.transaction_id == receipt)
            .and_then(|record| quarantine_run_of(&record.transaction))
            .map(str::to_owned);
        match run {
            Some(run) => self.put_selection_back(&run),
            None => self.undo_history_entry(receipt),
        }
    }

    /// Puts files back, one receipt after another.
    pub(super) fn put_back(&mut self, wanted: Vec<PutBack>) {
        if self.undo_job.is_some() {
            return;
        }
        let files = wanted
            .iter()
            .map(|one| still_to_put_back(&self.repair_history, one))
            .sum();
        let bulk = &mut self.duplicate_review.bulk;
        bulk.trying = None;
        bulk.putting_back = wanted.into();
        bulk.putting_back_files = files;
        self.put_back_next();
    }

    fn put_selection_back(&mut self, run: &str) {
        if self.undo_job.is_some() {
            return;
        }
        let receipts = still_aside(&self.repair_history, run);
        let all = receipts
            .iter()
            .map(|receipt| (receipt.transaction_id.clone(), None))
            .collect();
        self.put_back(all);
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
        let files: usize = outcome
            .records
            .iter()
            .map(|record| record.transaction.applied_count())
            .sum();
        let mut message = match files {
            0 => "Nothing was moved.".to_string(),
            _ => format!(
                "Moved {files} file(s) of {} group(s) to EmuWiz quarantine. Nothing was deleted and no space is freed yet.",
                outcome.groups_moved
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
        let still_aside =
            |app: &Self, one: &PutBack| still_to_put_back(&app.repair_history, one) > 0;
        let tried = self.duplicate_review.bulk.trying.take();
        let trying = tried.is_some();
        let cut_short = tried.is_some_and(|one| still_aside(self, &one));
        if cut_short || self.duplicate_review.bulk.putting_back.is_empty() {
            // The checks of what came back were saved again: show them now,
            // once, when the last receipt is done.
            self.library_reload_wanted = true;
        }
        if cut_short {
            self.duplicate_review.bulk.putting_back.clear();
            return;
        }
        while let Some(next) = self.duplicate_review.bulk.putting_back.pop_front() {
            if still_aside(self, &next) {
                self.undo_receipt(&next.0, next.1.clone());
                self.duplicate_review.bulk.trying = Some(next);
                return;
            }
        }
        if trying {
            self.repair_result = Some(match self.duplicate_review.bulk.putting_back_files {
                1 => "The file is back where it was.".into(),
                files => format!("{files} files are back where they were."),
            });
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
                .max_height(220.0)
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
            for line in &review.lists {
                ui.colored_label(theme::warning(ui), line);
            }
            ui.label(super::duplicates_page::SAVES_CHECKED);
            ui.label("Nothing is deleted. Every file is checked again just before it moves. A group that no longer passes is left alone; the others still move. The quarantine is on the same disk, so no space is freed yet.");
            ui.label(super::duplicate_undo::HANDOVER_SAID);
            ui.label(UNDO_WHEN);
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
