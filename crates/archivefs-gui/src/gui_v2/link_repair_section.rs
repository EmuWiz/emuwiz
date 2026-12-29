//! "Repair links" on the Links part of "Library files check": repairs the
//! broken links whose file the check found at the same place inside the
//! folder it moved to, with a preview, progress, Cancel, results and one
//! Undo for the whole repair.
//!
//! What may be repaired comes only from the check
//! (`archivefs_core::collection_intelligence`): a link graded "Target
//! identified" (same relative path under a relocated folder, the file older
//! than the link) is chosen from the start. A file that shares only the
//! link's name is shown apart from those and is never chosen unless the
//! person ticks it, or its content is confirmed by checksum against their
//! own catalogues (`archivefs_core::repair::link_confirm`). An unresolved
//! link is listed as left alone, with why. The repair itself is
//! `archivefs_core::repair::link_repair`: links are renamed or made, never a
//! game file, journalled in parts with one receipt. Planning, repairing and
//! Undo run on a worker thread.

use super::activity::{CancelPolicy, Job, Phase};
use super::job_card;
use super::routes::Route;
use crate::ui::components::{
    ActionStyle, StatusTone, action_button, banner, card, detail_row, technical_details,
};
use archivefs_core::collection_intelligence::{LinkFinding, LinkGrade, ReconciliationReport};
use archivefs_core::job_progress::JobProgress;
use archivefs_core::repair::link_check::{BrokenLinkKind, kind_of};
use archivefs_core::repair::link_confirm::{Confirmation, confirm as confirm_content, system_of};
use archivefs_core::repair::link_repair::{
    LinkChange, LinkRepairOutcome, LinkRepairReceipt, latest_link_repair, plan_link_changes_in,
    repair_links, undo_link_repair,
};
use eframe::egui;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Instant;

pub(super) const WHAT_CHANGES: &str = "Only the links change: each repaired link is pointed at the file the check found. No game file is moved, copied, renamed or deleted. Every link's original text is recorded first, and one Undo puts every link back exactly as it was.";
const LEFT_ALONE: &str = "Links whose file was not found for certain are left exactly as they are. A file that only shares the name is never chosen for you.";
const ROW_HEIGHT: f32 = 22.0;
/// The lists keep this height inside the page's own scrolling.
const LIST_HEIGHT: f32 = 220.0;

/// Where repair records are kept. Live uses EmuWiz's data folder; tests name
/// a folder.
#[derive(Clone, Default)]
pub(super) enum Records {
    #[default]
    Live,
    #[cfg(test)]
    Fixed(PathBuf),
}

impl Records {
    fn dir(&self) -> Result<PathBuf, String> {
        match self {
            Self::Live => archivefs_core::repair::link_repair::default_link_repair_dir(),
            #[cfg(test)]
            Self::Fixed(dir) => Ok(dir.clone()),
        }
    }
}

/// One link the check found a file for, as the preview shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Proposed {
    pub link: PathBuf,
    pub now: PathBuf,
    pub new_target: PathBuf,
    /// The found file's (device, inode) at the check: the repair refuses a
    /// file that is not that one any more.
    pub found: Option<(u64, u64)>,
}

/// The preview, built from the check's report alone (no file is read).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Preview {
    pub proposed: Vec<Proposed>,
    /// Links for which only a file of the same name was found. Never chosen
    /// by themselves; each is also in `left_alone`.
    pub by_name: Vec<Proposed>,
    /// Of `by_name`: the file is already in the link's own folder, so the
    /// link is not needed.
    pub beside: HashSet<PathBuf>,
    /// Broken links left alone, with why.
    pub left_alone: Vec<(PathBuf, String)>,
    /// Of those left alone: the real file is already in the link's folder.
    pub not_needed: usize,
    /// Of those left alone: the storage they lead to is not there now.
    pub unavailable: usize,
    pub library_folders: Vec<PathBuf>,
}

impl Preview {
    /// `link` as the person knows it: inside its library folder.
    fn in_library(&self, link: &Path) -> String {
        self.library_folders
            .iter()
            .filter_map(|folder| link.strip_prefix(folder).ok())
            .min_by_key(|inside| inside.components().count())
            .unwrap_or(link)
            .to_string_lossy()
            .into_owned()
    }

    pub(super) fn from_report(report: &ReconciliationReport) -> Self {
        let mut preview = Self {
            library_folders: report.library_folders.clone(),
            ..Self::default()
        };
        for link in &report.link_findings {
            match (link.grade, &link.found) {
                (LinkGrade::Resolves, _) => {}
                (LinkGrade::TargetIdentified, Some(found)) => {
                    preview.proposed.push(proposal(link, found))
                }
                _ => {
                    let kind = kind_of(link);
                    match kind {
                        Some(BrokenLinkKind::AlreadyHere(_)) => preview.not_needed += 1,
                        Some(BrokenLinkKind::Unavailable(_)) => preview.unavailable += 1,
                        _ => {}
                    }
                    if let (LinkGrade::PlausibleCandidate, Some(found)) = (link.grade, &link.found)
                    {
                        if matches!(kind, Some(BrokenLinkKind::AlreadyHere(_))) {
                            preview.beside.insert(link.link.clone());
                        }
                        preview.by_name.push(proposal(link, found));
                    }
                    preview
                        .left_alone
                        .push((link.link.clone(), why_left_alone(link, kind)));
                }
            }
        }
        preview
    }
}

fn proposal(link: &LinkFinding, found: &Path) -> Proposed {
    Proposed {
        link: link.link.clone(),
        now: link.stored_target.clone(),
        new_target: found.to_path_buf(),
        found: link.found_device.zip(link.found_inode),
    }
}

fn why_left_alone(link: &LinkFinding, kind: Option<BrokenLinkKind>) -> String {
    if let Some(BrokenLinkKind::AlreadyHere(found)) = &kind {
        return format!(
            "not needed: a real file with this name is already in the same folder ({})",
            found.display()
        );
    }
    if link.grade == LinkGrade::Unresolved
        && let Some(BrokenLinkKind::Unavailable(location)) = &kind
    {
        return format!(
            "not available: {} is not connected, or is empty; connect it and check again",
            location.display()
        );
    }
    match (link.grade, &link.found) {
        (LinkGrade::PlausibleCandidate, Some(found)) => format!(
            "only a possible match was found ({}); it is not chosen without certainty",
            found.display()
        ),
        (LinkGrade::PlausibleCandidate, None) => {
            "only a possible match was found; it is not chosen without certainty".into()
        }
        (LinkGrade::TargetIdentified, None) => "the found file was not recorded".into(),
        _ => match link.cause {
            Some(cause) => format!("its file was not found ({})", cause.label()),
            None => "its file was not found".into(),
        },
    }
}

/// What a finished repair did, as the results show it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Results {
    pub repaired: Vec<PathBuf>,
    /// Left alone: no certain file, refused by the final check, or not
    /// attempted after Cancel or a failure.
    pub skipped: Vec<(PathBuf, String)>,
    pub failed: Vec<(PathBuf, String)>,
    pub stopped: bool,
    /// The receipt, when anything was changed (for Undo).
    pub receipt: Option<PathBuf>,
    /// The library folders holding the repaired links: their games appear
    /// in the library after a scan of these.
    pub scan_folders: Vec<PathBuf>,
}

enum Message {
    Progress(JobProgress),
    Repaired(Box<Result<Results, String>>),
    Undone(Box<Result<LinkRepairReceipt, String>>),
    /// What the checksums said, by link, and whether every file was read.
    Confirmed(Box<(HashMap<PathBuf, Confirmation>, bool)>),
}

struct Worker {
    job: Job,
    receiver: Receiver<Message>,
}

/// An earlier repair that can still be undone.
#[derive(Clone)]
struct Earlier {
    path: PathBuf,
    changed: usize,
    unfinished: bool,
}

#[derive(Default)]
pub(super) struct State {
    records: Records,
    preview: Option<(u64, Arc<Preview>)>,
    confirming: bool,
    worker: Option<Worker>,
    results: Option<Results>,
    undone: Option<String>,
    error: Option<String>,
    earlier: Option<(Instant, Option<Earlier>)>,
    show_left_alone: bool,
    /// The name-only links the person ticked, or a checksum confirmed.
    chosen: HashSet<PathBuf>,
    /// What the checksums said, by link.
    confirmed: HashMap<PathBuf, Confirmation>,
    /// The records being looked at off the UI thread.
    looking: Option<std::sync::mpsc::Receiver<Look>>,
    /// A library scan is running, so another cannot be started.
    pub(super) scan_running: bool,
    /// The person asked for these folders to be scanned.
    scan_asked: Option<Vec<PathBuf>>,
}

/// What a look at the repair records found: the newest repair that can be
/// undone, and whether the shown result's receipt is gone (an Undo from
/// History renames it).
struct Look {
    earlier: Option<Earlier>,
    /// The shown result's receipt, when it is gone, and whether it was
    /// finalised (not undone).
    receipt_gone: Option<(PathBuf, bool)>,
}

fn look_at(dir: Option<PathBuf>, receipt: Option<PathBuf>) -> Look {
    Look {
        earlier: dir
            .and_then(|dir| latest_link_repair(&dir))
            .map(|(path, receipt)| Earlier {
                path,
                changed: receipt.changed,
                unfinished: receipt.unfinished,
            }),
        receipt_gone: receipt
            .filter(|receipt| std::fs::symlink_metadata(receipt).is_err())
            .map(|receipt| {
                let finalised =
                    archivefs_core::repair::link_repair::link_repair_was_finalised(&receipt);
                (receipt, finalised)
            }),
    }
}

/// How often the page looks again at the repair records, so an Undo made in
/// History shows here too.
const RECHECK: std::time::Duration = std::time::Duration::from_secs(2);

impl State {
    #[cfg(test)]
    pub(super) fn with_records(dir: PathBuf) -> Self {
        Self {
            records: Records::Fixed(dir),
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub(super) fn busy(&self) -> bool {
        self.worker.is_some()
    }

    #[cfg(test)]
    pub(super) fn results(&self) -> Option<&Results> {
        self.results.as_ref()
    }

    #[cfg(test)]
    pub(super) fn cancel_flag(&self) -> Option<Arc<AtomicBool>> {
        self.worker
            .as_ref()
            .and_then(|worker| worker.job.cancel.clone())
    }

    /// The folders to scan, once, when the person asked for it.
    pub(super) fn take_scan_request(&mut self) -> Option<Vec<PathBuf>> {
        self.scan_asked.take()
    }

    fn preview(&mut self, report: &ReconciliationReport) -> Arc<Preview> {
        let key = report.generated_at_unix ^ report.link_findings.len() as u64;
        match &self.preview {
            Some((held, preview)) if *held == key => preview.clone(),
            _ => {
                let preview = Arc::new(Preview::from_report(report));
                self.preview = Some((key, preview.clone()));
                self.chosen.clear();
                self.confirmed.clear();
                preview
            }
        }
    }

    /// The newest earlier repair that can still be undone, as last looked
    /// up ([`Self::look`]).
    fn earlier(&self) -> Option<Earlier> {
        self.earlier
            .as_ref()
            .and_then(|(_, earlier)| earlier.clone())
    }

    fn apply_look(&mut self, look: Look) {
        self.earlier = Some((Instant::now(), look.earlier));
        if let Some((gone, finalised)) = look.receipt_gone
            && let Some(results) = &mut self.results
            && results.receipt.as_ref() == Some(&gone)
        {
            results.receipt = None;
            self.undone = Some(if finalised {
                "This repair was finalised from History: its original links were removed, so it can no longer be undone."
                    .into()
            } else {
                "This repair was undone from History: its links are back exactly as they were."
                    .into()
            });
        }
    }

    /// Looks at the repair records again, off the UI thread, every
    /// [`RECHECK`]: so a repair undone in History shows here too.
    fn look(&mut self, context: &egui::Context) {
        if let Some(receiver) = &self.looking {
            match receiver.try_recv() {
                Ok(look) => {
                    self.looking = None;
                    self.apply_look(look);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => return,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.looking = None,
            }
        }
        if self
            .earlier
            .as_ref()
            .is_some_and(|(at, _)| at.elapsed() < RECHECK)
        {
            return;
        }
        let dir = self.records.dir().ok();
        let receipt = self
            .results
            .as_ref()
            .and_then(|results| results.receipt.clone());
        let (sender, receiver) = std::sync::mpsc::channel();
        self.looking = Some(receiver);
        let context = context.clone();
        crate::gui_v2::backend::spawn_worker(move || {
            let _ = sender.send(look_at(dir, receipt));
            context.request_repaint();
        });
    }

    /// Tests: [`Self::look`] done here and now.
    #[cfg(test)]
    fn look_now(&mut self) {
        let look = look_at(
            self.records.dir().ok(),
            self.results
                .as_ref()
                .and_then(|results| results.receipt.clone()),
        );
        self.apply_look(look);
    }

    fn job(title: &str, phase: &str, cancel: Option<Arc<AtomicBool>>) -> Job {
        Job {
            title: title.into(),
            phase: Phase::Running,
            progress: Some(JobProgress::new(phase, "links")),
            item: None,
            cancel_policy: CancelPolicy::AfterCurrentStep,
            summary: String::new(),
            technical: String::new(),
            result: Route::LibraryFiles,
            cancel,
            started: Some(Instant::now()),
            finished: None,
            library_work: true,
            library_work_for: None,
        }
    }

    /// What a repair would change now: every link whose file was moved, and
    /// the name-only ones that were chosen.
    fn to_repair<'a>(&'a self, preview: &'a Preview) -> impl Iterator<Item = &'a Proposed> {
        preview.proposed.iter().chain(
            preview
                .by_name
                .iter()
                .filter(|named| self.chosen.contains(&named.link)),
        )
    }

    /// Reads each found file once and looks its checksum up in the person's
    /// catalogues, off the interface thread. Changes nothing.
    fn start_confirm(&mut self, ctx: &egui::Context, preview: &Arc<Preview>) {
        if self.worker.is_some() {
            return;
        }
        self.error = None;
        let cancel = Arc::new(AtomicBool::new(false));
        let mut job = Self::job(
            "Checking the found files",
            "Reading your catalogues",
            Some(cancel.clone()),
        );
        job.progress = Some(JobProgress::new("Reading your catalogues", "files"));
        let (sender, receiver) = mpsc::channel();
        self.worker = Some(Worker { job, receiver });
        let preview = preview.clone();
        let ctx = ctx.clone();
        crate::gui_v2::backend::spawn_worker(move || {
            let answer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                confirm_all(&preview, &cancel, &mut |done, total| {
                    let mut progress =
                        JobProgress::new("Reading the found files", "files").with_total(total);
                    progress.completed = done;
                    let _ = sender.send(Message::Progress(progress));
                    ctx.request_repaint();
                })
            }));
            if let Ok(answer) = answer {
                let _ = sender.send(Message::Confirmed(Box::new(answer)));
            }
            ctx.request_repaint();
        });
    }

    /// Takes the checksums' answer. A name-only file confirmed under the
    /// link's own name is chosen, unless the link is not needed at all.
    fn take_confirmed(&mut self, confirmed: HashMap<PathBuf, Confirmation>) {
        if let Some((_, preview)) = &self.preview {
            self.chosen.extend(
                preview
                    .by_name
                    .iter()
                    .map(|named| &named.link)
                    .filter(|link| {
                        !preview.beside.contains(*link)
                            && confirmed.get(*link).is_some_and(Confirmation::is_confirmed)
                    })
                    .cloned(),
            );
        }
        self.confirmed = confirmed;
    }

    pub(super) fn start_repair(&mut self, ctx: &egui::Context, preview: &Preview) {
        if self.worker.is_some() || self.to_repair(preview).next().is_none() {
            return;
        }
        let dir = match self.records.dir() {
            Ok(dir) => dir,
            Err(error) => {
                self.error = Some(error);
                return;
            }
        };
        self.error = None;
        self.results = None;
        self.undone = None;
        let cancel = Arc::new(AtomicBool::new(false));
        let job = Self::job("Repairing links", "Repairing links", Some(cancel.clone()));
        let (sender, receiver) = mpsc::channel();
        let changes: Vec<LinkChange> = self
            .to_repair(preview)
            .map(|proposed| LinkChange {
                link: proposed.link.clone(),
                new_target: Some(proposed.new_target.clone()),
                // Exactly what the check saw: a link re-pointed since, or a
                // found file replaced since, is left alone with why.
                expected_stored: Some(proposed.now.clone()),
                expected_target: proposed.found,
            })
            .collect();
        let roots = preview.library_folders.clone();
        let left_alone = preview
            .left_alone
            .iter()
            .filter(|(link, _)| !self.chosen.contains(link))
            .cloned()
            .collect();
        let ctx = ctx.clone();
        self.worker = Some(Worker { job, receiver });
        crate::gui_v2::backend::spawn_worker(move || {
            let result =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run_repair(
                        &dir,
                        &roots,
                        &changes,
                        left_alone,
                        &cancel,
                        &mut |done, total| {
                            let _ = sender.send(Message::Progress({
                                let mut progress = JobProgress::new("Repairing links", "links")
                                    .with_total(total as u64);
                                progress.completed = done as u64;
                                progress
                            }));
                            ctx.request_repaint();
                        },
                    )
                }))
                .unwrap_or_else(|_| {
                    Err("The repair stopped unexpectedly. Use Undo to put back anything it changed."
                    .into())
                });
            let _ = sender.send(Message::Repaired(Box::new(result)));
            ctx.request_repaint();
        });
    }

    pub(super) fn start_undo(&mut self, ctx: &egui::Context, receipt: PathBuf) {
        if self.worker.is_some() {
            return;
        }
        self.error = None;
        let job = Self::job("Undoing the link repair", "Putting links back", None);
        let (sender, receiver) = mpsc::channel();
        let ctx = ctx.clone();
        self.worker = Some(Worker { job, receiver });
        crate::gui_v2::backend::spawn_worker(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                undo_link_repair(&receipt, &mut |done, total| {
                    let mut progress =
                        JobProgress::new("Putting links back", "parts").with_total(total as u64);
                    progress.completed = done as u64;
                    let _ = sender.send(Message::Progress(progress));
                    ctx.request_repaint();
                })
            }))
            .unwrap_or_else(|_| Err("Undo stopped unexpectedly; it can be tried again.".into()));
            let _ = sender.send(Message::Undone(Box::new(result)));
            ctx.request_repaint();
        });
    }

    fn cancel(&self) {
        if let Some(cancel) = self
            .worker
            .as_ref()
            .and_then(|worker| worker.job.cancel.as_ref())
        {
            cancel.store(true, Ordering::SeqCst);
        }
    }

    pub(super) fn poll(&mut self) {
        loop {
            let Some(worker) = &mut self.worker else {
                return;
            };
            match worker.receiver.try_recv() {
                Ok(Message::Progress(progress)) => worker.job.progress = Some(progress),
                Ok(Message::Repaired(result)) => {
                    self.worker = None;
                    self.earlier = None;
                    match *result {
                        Ok(results) => self.results = Some(results),
                        Err(error) => self.error = Some(error),
                    }
                }
                Ok(Message::Confirmed(answer)) => {
                    self.worker = None;
                    let (confirmed, complete) = *answer;
                    self.take_confirmed(confirmed);
                    if !complete {
                        self.error = Some(
                            "The checksum check was stopped; only some files were checked.".into(),
                        );
                    }
                }
                Ok(Message::Undone(result)) => {
                    self.worker = None;
                    self.earlier = None;
                    match *result {
                        Ok(receipt) => {
                            self.results = None;
                            self.undone = Some(format!(
                                "Undo finished: {} repaired link{} are back exactly as they were.",
                                receipt.changed,
                                if receipt.changed == 1 { "" } else { "s" }
                            ));
                        }
                        Err(error) => {
                            self.error = Some(format!(
                                "Undo did not finish: {error}. Nothing is lost; Undo can be tried again."
                            ))
                        }
                    }
                }
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    self.worker = None;
                    self.error = Some(
                        "The repair stopped unexpectedly. Use Undo to put back anything it changed."
                            .into(),
                    );
                }
            }
        }
    }
}

/// Every found file of `preview` against the configured catalogues of the
/// systems its links are filed under. False when it was stopped part-way.
fn confirm_all(
    preview: &Preview,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
) -> (HashMap<PathBuf, Confirmation>, bool) {
    let found: Vec<&Proposed> = preview.proposed.iter().chain(&preview.by_name).collect();
    let system = |link: &Path| {
        let folder = preview
            .library_folders
            .iter()
            .filter(|folder| link.starts_with(folder))
            .max_by_key(|folder| folder.components().count())?;
        system_of(link, folder)
    };
    let mut systems: Vec<&'static str> = found
        .iter()
        .filter_map(|proposed| system(&proposed.link))
        .collect();
    systems.sort_unstable();
    systems.dedup();
    let configured = archivefs_core::dat::sources::default_dat_sources_config_path()
        .map(|path| archivefs_core::dat::configured_catalogues::load_configured_catalogues(&path))
        .unwrap_or_default();
    let (catalogues, complete) =
        archivefs_core::folder_platform_check::load_catalogues_for(&configured, &systems, cancel);
    let mut answers = HashMap::new();
    if !complete {
        return (answers, false);
    }
    let total = found.len() as u64;
    for (done, proposed) in found.into_iter().enumerate() {
        if cancel.load(Ordering::SeqCst) {
            return (answers, false);
        }
        progress(done as u64, total);
        answers.insert(
            proposed.link.clone(),
            confirm_content(
                &proposed.link,
                &proposed.new_target,
                system(&proposed.link),
                &catalogues,
            ),
        );
    }
    (answers, true)
}

/// Plans (the final check of every link and target) and repairs, off the
/// interface thread.
fn run_repair(
    dir: &Path,
    roots: &[PathBuf],
    changes: &[LinkChange],
    left_alone: Vec<(PathBuf, String)>,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<Results, String> {
    if roots.is_empty() {
        return Err("The check did not name the library folders; run the check again.".into());
    }
    std::fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    let plan = plan_link_changes_in(roots, changes);
    let mut results = Results {
        skipped: left_alone,
        ..Results::default()
    };
    results.skipped.extend(
        plan.refused
            .iter()
            .map(|(link, why)| (link.clone(), format!("not repaired: {why}"))),
    );
    if plan.changes.is_empty() {
        return Ok(results);
    }
    let LinkRepairOutcome {
        receipt,
        repaired,
        failed,
        not_attempted,
        stopped,
        changed,
    } = repair_links(&plan, dir, cancel, progress)?;
    results.skipped.extend(
        changed
            .into_iter()
            .map(|(link, why)| (link, format!("not repaired: {why}"))),
    );
    results.scan_folders = roots
        .iter()
        .filter(|root| repaired.iter().any(|link| link.starts_with(root)))
        .cloned()
        .collect();
    results.repaired = repaired;
    results.failed = failed;
    results.stopped = stopped;
    let why = if stopped {
        "not attempted: the repair was stopped"
    } else {
        "not attempted: the repair stopped at a failure"
    };
    results.skipped.extend(
        not_attempted
            .into_iter()
            .map(|link| (link, why.to_string())),
    );
    results.receipt =
        receipt.map(|receipt| dir.join(format!("link-repair-{}.json", receipt.hold_transaction)));
    Ok(results)
}

fn plural(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// Draws the "Repair links" part.
pub(super) fn show(ui: &mut egui::Ui, state: &mut State, report: &ReconciliationReport) {
    state.poll();
    let preview = state.preview(report);
    if let Some(error) = &state.error {
        banner(ui, "Could not complete", error, StatusTone::Blocked);
    }
    if let Some(undone) = &state.undone {
        banner(ui, "Links put back", undone, StatusTone::Success);
    }
    if let Some(worker) = &state.worker {
        let mut cancel = false;
        card(ui, |ui| {
            cancel = job_card::show(ui, &worker.job, false).cancel;
        });
        if cancel {
            state.cancel();
        }
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(250));
        return;
    }
    state.look(ui.ctx());
    ui.ctx().request_repaint_after(RECHECK);
    if let Some(results) = state.results.clone() {
        show_results(ui, state, &results);
        return;
    }
    if let Some(earlier) = state.earlier() {
        card(ui, |ui| {
            ui.strong("An earlier link repair can be undone");
            ui.label(format!(
                "{} repaired{}. Undo puts every one of them back exactly as it was.",
                plural(earlier.changed, "link was", "links were"),
                if earlier.unfinished {
                    ", and it was interrupted part-way (Undo also finishes putting those back)"
                } else {
                    ""
                }
            ));
            if action_button(ui, "Undo the earlier repair", ActionStyle::Secondary, true).clicked()
            {
                state.start_undo(ui.ctx(), earlier.path.clone());
            }
        });
    }
    card(ui, |ui| {
        ui.strong("Repair broken links");
        detail_row(
            ui,
            "Can be repaired",
            &plural(preview.proposed.len(), "link", "links"),
        );
        if !preview.by_name.is_empty() {
            detail_row(
                ui,
                "Only a file of the same name was found",
                &format!(
                    "{}, {} chosen",
                    plural(preview.by_name.len(), "link", "links"),
                    state.chosen.len()
                ),
            );
        }
        detail_row(
            ui,
            "Left alone",
            &plural(
                preview.left_alone.len() - state.chosen.len(),
                "link",
                "links",
            ),
        );
        if preview.not_needed > 0 {
            detail_row(
                ui,
                "Of these, not needed",
                &format!(
                    "{} (the real file is already in the same folder)",
                    plural(preview.not_needed, "link", "links")
                ),
            );
        }
        if preview.unavailable > 0 {
            detail_row(
                ui,
                "Of these, not available now",
                &format!(
                    "{} (the storage is not connected, or is empty)",
                    plural(preview.unavailable, "link", "links")
                ),
            );
        }
        ui.label("A link is chosen for you only when the check found its file at the same place inside the folder it was moved to, and that file is older than the link.");
        ui.label(WHAT_CHANGES);
        ui.label(LEFT_ALONE);
        ui.label("The repair runs in the background, shows its progress and can be stopped; links already repaired stay repaired until you choose Undo.");
        let count = state.to_repair(&preview).count();
        let label = format!("Repair {}…", plural(count, "link", "links"));
        ui.horizontal_wrapped(|ui| {
            if action_button(ui, &label, ActionStyle::Primary, count > 0).clicked() {
                state.confirming = true;
            }
            if action_button(
                ui,
                "Check the found files by checksum",
                ActionStyle::Secondary,
                !preview.proposed.is_empty() || !preview.by_name.is_empty(),
            )
            .on_hover_text("Reads each found file once and looks it up in your own catalogues (DATs). Nothing is changed.")
            .clicked()
            {
                state.start_confirm(ui.ctx(), &preview);
            }
        });
        if let Some(summary) = confirmed_summary(&state.confirmed) {
            ui.label(summary);
        }
    });
    if !preview.proposed.is_empty() {
        ui.label("Found where the folder was moved to (these are repaired):");
        egui::ScrollArea::both()
            .id_salt("link_repair_preview")
            .max_height(LIST_HEIGHT)
            .min_scrolled_height(LIST_HEIGHT)
            .auto_shrink([false, true])
            .show_rows(ui, ROW_HEIGHT, preview.proposed.len(), |ui, rows| {
                for row in rows {
                    let proposed = &preview.proposed[row];
                    ui.horizontal(|ui| {
                        evidence(ui, state.confirmed.get(&proposed.link), "Folder moved");
                        ui.monospace(preview.in_library(&proposed.link));
                        ui.label("->");
                        ui.monospace(proposed.new_target.to_string_lossy());
                    });
                }
            });
    }
    if !preview.by_name.is_empty() {
        name_only(ui, state, &preview);
    }
    if !preview.left_alone.is_empty() {
        ui.checkbox(
            &mut state.show_left_alone,
            format!(
                "Show the {} left alone, with why",
                plural(preview.left_alone.len(), "link", "links")
            ),
        );
        if state.show_left_alone {
            reasons(ui, "link_repair_left_alone", &preview.left_alone);
        }
    }
    if state.confirming {
        match confirm(ui.ctx(), preview.proposed.len(), state.chosen.len()) {
            Some(true) => {
                state.confirming = false;
                state.start_repair(ui.ctx(), &preview);
            }
            Some(false) => state.confirming = false,
            None => {}
        }
    }
}

/// How sure the found file is, first in its row so that no long path hides
/// it. The whole answer is in the hover text.
fn evidence(ui: &mut egui::Ui, confirmed: Option<&Confirmation>, otherwise: &str) {
    let (said, tone) = match confirmed {
        Some(Confirmation::SameName { .. }) => (
            format!("{otherwise}, checksum confirmed"),
            StatusTone::Success,
        ),
        Some(Confirmation::OtherName { .. }) => (
            format!("{otherwise}, checksum is another game"),
            StatusTone::Warning,
        ),
        Some(Confirmation::NotListed) => (
            format!("{otherwise}, not in your catalogues"),
            StatusTone::Pending,
        ),
        Some(Confirmation::NotRead(_)) => {
            (format!("{otherwise}, not checked"), StatusTone::Pending)
        }
        None => (otherwise.to_string(), StatusTone::Pending),
    };
    let shown = ui.label(egui::RichText::new(said).color(tone.color(ui)).strong());
    if let Some(confirmation) = confirmed {
        shown.on_hover_text(confirmation.describe());
    }
}

fn confirmed_summary(confirmed: &HashMap<PathBuf, Confirmation>) -> Option<String> {
    if confirmed.is_empty() {
        return None;
    }
    let count = |wanted: fn(&Confirmation) -> bool| {
        confirmed.values().filter(|found| wanted(found)).count()
    };
    Some(format!(
        "Checksums: {} confirmed under the link's own name, {} known under another name, {} in none of your catalogues, {} not checked. Not being in a catalogue does not mean a file is damaged.",
        count(Confirmation::is_confirmed),
        count(|found| matches!(found, Confirmation::OtherName { .. })),
        count(|found| matches!(found, Confirmation::NotListed)),
        count(|found| matches!(found, Confirmation::NotRead(_))),
    ))
}

/// The links for which only a file of the same name was found: apart from
/// the others, and chosen one by one.
fn name_only(ui: &mut egui::Ui, state: &mut State, preview: &Preview) {
    card(ui, |ui| {
        ui.strong("Only a file of the same name was found");
        ui.label("The same name does not prove it is the same game, so none of these is chosen for you. Tick the ones you want to point at the file shown. A file whose checksum your catalogues confirm under the same name is ticked after the checksum check, unless the link is not needed.");
        ui.horizontal_wrapped(|ui| {
            if action_button(
                ui,
                "Tick all except those not needed",
                ActionStyle::Secondary,
                true,
            )
            .clicked()
            {
                state.chosen.extend(
                    preview
                        .by_name
                        .iter()
                        .map(|named| &named.link)
                        .filter(|link| !preview.beside.contains(*link))
                        .cloned(),
                );
            }
            if action_button(
                ui,
                "Tick none",
                ActionStyle::Secondary,
                !state.chosen.is_empty(),
            )
            .clicked()
            {
                state.chosen.clear();
            }
        });
        egui::ScrollArea::both()
            .id_salt("link_repair_by_name")
            .max_height(LIST_HEIGHT)
            .min_scrolled_height(LIST_HEIGHT)
            .auto_shrink([false, true])
            .show_rows(ui, ROW_HEIGHT, preview.by_name.len(), |ui, rows| {
                for row in rows {
                    let named = &preview.by_name[row];
                    ui.horizontal(|ui| {
                        let mut ticked = state.chosen.contains(&named.link);
                        let name = egui::RichText::new(preview.in_library(&named.link)).monospace();
                        let ticked_now = ui.checkbox(&mut ticked, "").changed();
                        let otherwise = if preview.beside.contains(&named.link) {
                            "Not needed"
                        } else {
                            "Name only"
                        };
                        evidence(ui, state.confirmed.get(&named.link), otherwise);
                        if ticked_now {
                            if ticked {
                                state.chosen.insert(named.link.clone());
                            } else {
                                state.chosen.remove(&named.link);
                            }
                        }
                        ui.label(name);
                        ui.label("->");
                        ui.monospace(named.new_target.to_string_lossy());
                    });
                }
            });
    });
}

fn reasons(ui: &mut egui::Ui, id: &str, rows: &[(PathBuf, String)]) {
    egui::ScrollArea::vertical()
        .id_salt(id)
        .max_height(LIST_HEIGHT)
        .min_scrolled_height(LIST_HEIGHT)
        .auto_shrink([false, true])
        .show_rows(ui, ROW_HEIGHT, rows.len(), |ui, range| {
            for row in range {
                let (link, why) = &rows[row];
                ui.horizontal(|ui| {
                    ui.monospace(link.to_string_lossy());
                    ui.label(format!("— {why}"));
                });
            }
        });
}

fn show_results(ui: &mut egui::Ui, state: &mut State, results: &Results) {
    let title = match (results.stopped, results.failed.is_empty()) {
        (true, _) => "Link repair stopped",
        (false, false) => "Link repair stopped at a failure",
        (false, true) => "Link repair finished",
    };
    card(ui, |ui| {
        ui.strong(title);
        detail_row(
            ui,
            "Repaired",
            &plural(results.repaired.len(), "link", "links"),
        );
        detail_row(
            ui,
            "Skipped",
            &plural(results.skipped.len(), "link", "links"),
        );
        detail_row(ui, "Failed", &plural(results.failed.len(), "link", "links"));
        if results.stopped {
            ui.label("Stopped as asked, at a safe point. The links repaired so far stay repaired; the rest were not touched.");
        }
        if !results.failed.is_empty() {
            ui.label("The links that failed are back exactly as they were before the repair.");
        }
        ui.horizontal_wrapped(|ui| {
            if let Some(receipt) = &results.receipt {
                if action_button(ui, "Undo this repair", ActionStyle::Secondary, true).clicked() {
                    state.start_undo(ui.ctx(), receipt.clone());
                }
                ui.label("Undo puts every repaired link back exactly as it was.");
            }
            if results.receipt.is_some() {
                ui.label(
                    "To stop keeping Undo (and remove the original links EmuWiz keeps for it), \
                     use Finalise in History & Undo. Nothing is removed until you do.",
                );
            }
            if action_button(ui, "Done", ActionStyle::Secondary, true).clicked() {
                state.results = None;
            }
        });
        ui.label("Run the check again to see your links as they are now.");
    });
    if !results.scan_folders.is_empty() {
        card(ui, |ui| {
            ui.strong("Show the repaired games in your library");
            ui.label("The repaired games appear in your library after a scan. It is the ordinary library scan and changes no game file:");
            for folder in &results.scan_folders {
                ui.monospace(folder.to_string_lossy());
            }
            let label = if results.scan_folders.len() == 1 {
                "Scan this folder now"
            } else {
                "Scan these folders now"
            };
            if action_button(ui, label, ActionStyle::Primary, !state.scan_running).clicked() {
                state.scan_asked = Some(results.scan_folders.clone());
            }
            if state.scan_running {
                ui.label("A library scan is already running; its progress is in Activity.");
            }
        });
    }
    if !results.failed.is_empty() {
        ui.label("Failed:");
        reasons(ui, "link_repair_failed", &results.failed);
    }
    if !results.skipped.is_empty() {
        ui.label("Skipped:");
        reasons(ui, "link_repair_skipped", &results.skipped);
    }
    if !results.repaired.is_empty() {
        technical_details(ui, "Repaired links", |ui| {
            egui::ScrollArea::vertical()
                .id_salt("link_repair_repaired")
                .max_height(LIST_HEIGHT)
                .min_scrolled_height(LIST_HEIGHT)
                .show_rows(ui, ROW_HEIGHT, results.repaired.len(), |ui, range| {
                    for row in range {
                        ui.monospace(results.repaired[row].to_string_lossy());
                    }
                });
        });
    }
}

/// The confirmation. `Some(true)` repairs, `Some(false)` keeps the links.
fn confirm(context: &egui::Context, moved: usize, chosen: usize) -> Option<bool> {
    let id = egui::Id::new("link_repair_confirm");
    let mut answer = None;
    let modal = egui::Modal::new(id).show(context, |ui| {
        ui.set_max_width(600.0);
        ui.strong(format!(
            "Repair {}?",
            plural(moved + chosen, "broken link", "broken links")
        ));
        if chosen > 0 {
            ui.label(format!(
                "{moved} were found where their folder moved to. {chosen} you chose, or a checksum confirmed, from the files that share the link's name."
            ));
        }
        ui.label(WHAT_CHANGES);
        ui.label(LEFT_ALONE);
        ui.label("A large repair can take a while; it runs in the background and can be stopped.");
        ui.horizontal(|ui| {
            if ui.button("Keep the links as they are").clicked() {
                answer = Some(false);
            }
            if action_button(ui, "Repair links", ActionStyle::Primary, true).clicked() {
                answer = Some(true);
            }
        });
    });
    if answer.is_none() && modal.should_close() {
        answer = Some(false);
    }
    answer
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::time::Duration;

    struct Scene {
        _dir: tempfile::TempDir,
        library: PathBuf,
        games: PathBuf,
        moved: PathBuf,
        records: PathBuf,
        preview: Preview,
    }

    /// Links in a library folder pointing into a folder that has since been
    /// moved; the check found `found` of them and left one alone.
    fn scene(found: usize) -> Scene {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let library = root.join("library");
        let games = library.join("atari-st");
        let old = root.join("downloads/old/Atari ST");
        let moved = root.join("downloads/Atari ST");
        let records = root.join("records");
        for folder in [&games, &moved] {
            std::fs::create_dir_all(folder).unwrap();
        }
        let mut proposed = Vec::new();
        for number in 0..found {
            let name = format!("Game {number}.st");
            std::fs::write(moved.join(&name), format!("disk {number}")).unwrap();
            symlink(old.join(&name), games.join(&name)).unwrap();
            let found = {
                use std::os::unix::fs::MetadataExt;
                let metadata = std::fs::metadata(moved.join(&name)).unwrap();
                Some((metadata.dev(), metadata.ino()))
            };
            proposed.push(Proposed {
                link: games.join(&name),
                now: old.join(&name),
                new_target: moved.join(&name),
                found,
            });
        }
        symlink(old.join("Lost.st"), games.join("Lost.st")).unwrap();
        let preview = Preview {
            proposed,
            left_alone: vec![(games.join("Lost.st"), "its file was not found".into())],
            library_folders: vec![library.clone()],
            ..Preview::default()
        };
        Scene {
            _dir: dir,
            library,
            games,
            moved,
            records,
            preview,
        }
    }

    fn texts(folder: &Path) -> Vec<(String, PathBuf)> {
        let mut out: Vec<_> = std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| {
                let path = entry.unwrap().path();
                (
                    path.file_name().unwrap().to_string_lossy().into_owned(),
                    std::fs::read_link(&path).unwrap(),
                )
            })
            .collect();
        out.sort();
        out
    }

    fn finish(state: &mut State) {
        let until = Instant::now() + Duration::from_secs(60);
        while state.busy() {
            assert!(Instant::now() < until, "the worker did not finish");
            std::thread::sleep(Duration::from_millis(10));
            state.poll();
        }
    }

    #[test]
    fn a_repair_from_the_preview_repairs_the_found_links_and_one_undo_puts_them_back() {
        let s = scene(3);
        let before = texts(&s.games);
        let ctx = egui::Context::default();
        let mut state = State::with_records(s.records.clone());
        state.start_repair(&ctx, &s.preview);
        assert!(state.busy(), "the repair runs on a worker");
        finish(&mut state);
        let results = state.results().expect("results shown").clone();
        assert_eq!(results.repaired.len(), 3);
        assert!(results.failed.is_empty());
        assert!(!results.stopped);
        assert_eq!(results.scan_folders, std::slice::from_ref(&s.library));
        assert_eq!(
            results.skipped, s.preview.left_alone,
            "left alone, with why"
        );
        for proposed in &s.preview.proposed {
            assert_eq!(
                std::fs::read_link(&proposed.link).unwrap(),
                proposed.new_target
            );
        }
        assert!(
            std::fs::read_link(s.games.join("Lost.st")).is_ok(),
            "the link without a certain file is untouched"
        );
        // Game files are never touched.
        assert_eq!(std::fs::read_dir(&s.moved).unwrap().count(), 3);

        let receipt = results.receipt.clone().expect("Undo is offered");
        state.start_undo(&ctx, receipt);
        finish(&mut state);
        assert_eq!(texts(&s.games), before, "every link exactly as it was");
        assert!(state.results().is_none());
        assert!(
            state
                .undone
                .as_deref()
                .unwrap()
                .contains("3 repaired links")
        );
        state.look_now();
        assert!(state.earlier().is_none(), "nothing left to undo");
        let _ = &s.library;
    }

    #[test]
    fn cancel_stops_at_a_safe_point_and_the_untouched_links_are_listed_as_skipped() {
        let s = scene(3);
        let before = texts(&s.games);
        let ctx = egui::Context::default();
        let mut state = State::with_records(s.records.clone());
        state.start_repair(&ctx, &s.preview);
        // Asked before the first part starts: nothing is changed.
        state.cancel_flag().unwrap().store(true, Ordering::SeqCst);
        finish(&mut state);
        let results = state.results().unwrap();
        assert!(results.stopped || results.repaired.len() == 3);
        if results.stopped {
            assert_eq!(texts(&s.games), before);
            assert!(
                results
                    .skipped
                    .iter()
                    .any(|(_, why)| why == "not attempted: the repair was stopped")
            );
        }
    }

    #[test]
    fn an_earlier_repair_not_undone_is_offered_for_undo_after_a_restart() {
        let s = scene(2);
        let before = texts(&s.games);
        let ctx = egui::Context::default();
        let mut first = State::with_records(s.records.clone());
        first.start_repair(&ctx, &s.preview);
        finish(&mut first);
        // A new session of the page finds it.
        let mut later = State::with_records(s.records.clone());
        later.look_now();
        let earlier = later.earlier().expect("offered");
        assert_eq!(earlier.changed, 2);
        later.start_undo(&ctx, earlier.path);
        finish(&mut later);
        assert_eq!(texts(&s.games), before);
    }

    #[test]
    fn history_lists_the_repair_and_an_undo_there_shows_on_the_repair_screen_once() {
        let s = scene(2);
        let before = texts(&s.games);
        let ctx = egui::Context::default();
        let mut screen = State::with_records(s.records.clone());
        screen.start_repair(&ctx, &s.preview);
        finish(&mut screen);
        assert!(screen.results().unwrap().receipt.is_some());

        let mut history = super::super::history_link_repair::State::for_dir(s.records.clone());
        let settle = |history: &mut super::super::history_link_repair::State| {
            let until = Instant::now() + Duration::from_secs(60);
            while history.busy() {
                assert!(Instant::now() < until);
                std::thread::sleep(Duration::from_millis(10));
                history.poll(&ctx);
            }
        };
        history.ensure_fresh(&ctx, true);
        settle(&mut history);
        let record = history.records()[0].clone();
        assert_eq!(record.receipt.changed, 2);
        assert!(!record.receipt.stopped && record.can_undo());
        assert!(record.started_unix > 0, "dated");

        history.start_undo(record.path.clone(), &ctx);
        settle(&mut history);
        assert_eq!(texts(&s.games), before, "same Undo, every link back");
        assert!(history.records()[0].undone, "History shows it undone");

        // The repair screen notices and no longer offers Undo.
        screen.look_now();
        assert!(screen.results().unwrap().receipt.is_none());
        assert!(
            screen
                .undone
                .as_deref()
                .unwrap()
                .contains("undone from History")
        );
        // A second Undo, from either place, is refused by the engine.
        screen.start_undo(&ctx, record.path.clone());
        finish(&mut screen);
        assert!(
            screen
                .error
                .as_deref()
                .unwrap()
                .contains("already been undone")
        );
    }

    #[test]
    fn finalising_in_history_ends_undo_on_both_screens_and_removes_only_retained_links() {
        let s = scene(2);
        let ctx = egui::Context::default();
        let mut screen = State::with_records(s.records.clone());
        screen.start_repair(&ctx, &s.preview);
        finish(&mut screen);
        let kept = |dir: &Path| {
            std::fs::read_dir(dir)
                .unwrap()
                .flatten()
                .filter(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with(".emuwiz-held-link.")
                })
                .count()
        };
        assert_eq!(kept(&s.games), 2, "kept for Undo until the owner finalises");

        let mut history = super::super::history_link_repair::State::for_dir(s.records.clone());
        let settle = |history: &mut super::super::history_link_repair::State| {
            let until = Instant::now() + Duration::from_secs(60);
            while history.busy() {
                assert!(Instant::now() < until);
                std::thread::sleep(Duration::from_millis(10));
                history.poll(&ctx);
            }
        };
        history.ensure_fresh(&ctx, true);
        settle(&mut history);
        let record = history.records()[0].clone();
        assert!(record.can_undo() && record.can_finalise());
        assert_eq!(kept(&s.games), 2, "listing it removes nothing");

        // Something else takes one retained link's place before it is finalised.
        let intruder = std::fs::read_dir(&s.games)
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .find(|path| {
                path.file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with(".emuwiz-held-link."))
            })
            .unwrap();
        std::fs::remove_file(&intruder).unwrap();
        std::fs::write(&intruder, "not a link").unwrap();

        history.start_finalise(record.path.clone(), &ctx);
        settle(&mut history);
        assert_eq!(kept(&s.games), 1, "only what could not be proved is left");
        assert_eq!(std::fs::read(&intruder).unwrap(), b"not a link");
        let pending = history.records()[0].clone();
        assert!(pending.finalised && pending.cleanup_pending && !pending.can_undo());
        assert!(
            history
                .notice_text()
                .unwrap()
                .contains("could not be proved"),
            "the notice survives the receipt's rename"
        );
        // Cleared by the owner, "Finish removing" completes it; Undo never returns.
        std::fs::remove_file(&intruder).unwrap();
        history.start_finalise(pending.path.clone(), &ctx);
        settle(&mut history);
        assert_eq!(kept(&s.games), 0, "the retained links are gone");
        assert!(history.records()[0].finalised && !history.records()[0].can_undo());
        assert!(!history.records()[0].cleanup_pending);

        // The repair screen says finalised, not undone, and offers no Undo.
        screen.look_now();
        assert!(screen.results().unwrap().receipt.is_none());
        assert!(
            screen
                .undone
                .as_deref()
                .unwrap()
                .contains("finalised from History")
        );
        // A late Undo from either place is refused by the engine, in words.
        screen.start_undo(&ctx, record.path.clone());
        finish(&mut screen);
        assert!(screen.error.as_deref().unwrap().contains("was finalised"));
        // The repaired links stay repaired.
        for link in ["Game 0.st", "Game 1.st"] {
            assert!(s.games.join(link).exists(), "{link} still resolves");
        }
    }

    #[test]
    fn a_link_repointed_or_a_found_file_replaced_since_the_check_is_left_alone_with_why() {
        // Review of 8c19d2ac, (1): the repair acts only on what the check saw.
        let s = scene(3);
        let ctx = egui::Context::default();
        // The person points game 0 somewhere of their own after the check.
        let own = s.games.join("Game 0.st");
        std::fs::remove_file(&own).unwrap();
        symlink("/elsewhere/mine.st", &own).unwrap();
        // A copy replaces the file the check found for game 1.
        let found = s.moved.join("Game 1.st");
        let copy = s.moved.join("copy.tmp");
        std::fs::write(&copy, "disk 1").unwrap();
        std::fs::rename(&copy, &found).unwrap();

        let mut state = State::with_records(s.records.clone());
        state.start_repair(&ctx, &s.preview);
        finish(&mut state);
        let results = state.results().unwrap();
        assert_eq!(results.repaired, vec![s.games.join("Game 2.st")]);
        let why = |link: &Path| {
            results
                .skipped
                .iter()
                .find(|(skipped, _)| skipped == link)
                .map(|(_, why)| why.clone())
                .unwrap_or_default()
        };
        assert!(
            why(&own).contains("changed since the check"),
            "{}",
            why(&own)
        );
        assert!(
            why(&s.games.join("Game 1.st")).contains("not the same file"),
            "{}",
            why(&s.games.join("Game 1.st"))
        );
        // Untouched: the person's own link and the unrepaired one.
        assert_eq!(
            std::fs::read_link(&own).unwrap(),
            PathBuf::from("/elsewhere/mine.st")
        );
        assert_ne!(
            std::fs::read_link(s.games.join("Game 1.st")).unwrap(),
            found
        );
    }

    #[test]
    fn after_a_repair_the_scan_of_its_library_folder_is_offered_and_asked_for_once() {
        let s = scene(2);
        let ctx = egui::Context::default();
        let mut state = State::with_records(s.records.clone());
        state.start_repair(&ctx, &s.preview);
        finish(&mut state);
        let results = state.results().unwrap().clone();
        let draw = |state: &mut State, events: Vec<egui::Event>| {
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1200.0, 1200.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| show_results(ui, state, &results));
                },
            );
            (
                crate::gui_v2::tests::text(&output),
                crate::gui_v2::tests::text_pos(&output, "Scan this folder now"),
            )
        };
        draw(&mut state, Vec::new());
        let (strings, button) = draw(&mut state, Vec::new());
        let shown = strings.join("\n");
        assert!(
            shown.contains("The repaired games appear in your library after a scan."),
            "{shown}"
        );
        assert!(shown.contains(&*s.library.to_string_lossy()), "{shown}");
        let button = button.expect("the scan is offered");
        let click = |state: &mut State| {
            for pressed in [true, false] {
                draw(
                    state,
                    vec![
                        egui::Event::PointerMoved(button),
                        egui::Event::PointerButton {
                            pos: button,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                );
            }
        };
        state.scan_running = true;
        click(&mut state);
        assert_eq!(state.take_scan_request(), None, "one scan at a time");
        state.scan_running = false;
        // A button answers only once it has been drawn enabled.
        draw(&mut state, Vec::new());
        click(&mut state);
        assert_eq!(state.take_scan_request(), Some(vec![s.library.clone()]));
        assert_eq!(state.take_scan_request(), None, "asked for once");
    }

    #[test]
    fn a_name_only_file_is_never_chosen_by_itself_and_is_repaired_only_when_ticked_or_confirmed() {
        let s = scene(2);
        let ctx = egui::Context::default();
        // "Lost.st" has a file of its name elsewhere; "Beside.st" has its
        // real file in its own folder tree.
        let elsewhere = s.moved.with_file_name("Elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let mut preview = s.preview.clone();
        for name in ["Lost.st", "Beside.st"] {
            std::fs::write(elsewhere.join(name), "a disk").unwrap();
            let link = s.games.join(name);
            if name == "Beside.st" {
                symlink("/emuwiz-test-old/Disks/Beside.st", &link).unwrap();
                preview.beside.insert(link.clone());
                preview.left_alone.push((link.clone(), "not needed".into()));
            }
            preview.by_name.push(Proposed {
                now: std::fs::read_link(&link).unwrap(),
                link,
                new_target: elsewhere.join(name),
                found: None,
            });
        }
        let (lost, beside) = (s.games.join("Lost.st"), s.games.join("Beside.st"));
        let mut state = State::with_records(s.records.clone());
        state.preview = Some((0, Arc::new(preview.clone())));
        assert_eq!(state.to_repair(&preview).count(), 2, "only the moved ones");

        // Content in no catalogue, or known under another name, chooses nothing.
        state.take_confirmed(HashMap::from([
            (lost.clone(), Confirmation::NotListed),
            (
                beside.clone(),
                Confirmation::OtherName {
                    name: "Another Game".into(),
                    catalogue: "a catalogue".into(),
                },
            ),
        ]));
        assert!(state.chosen.is_empty());

        // Confirmed under its own name: chosen, unless the link is not needed.
        let confirmed = Confirmation::SameName {
            catalogue: "a catalogue".into(),
        };
        state.take_confirmed(HashMap::from([
            (lost.clone(), confirmed.clone()),
            (beside.clone(), confirmed),
        ]));
        assert_eq!(state.chosen, HashSet::from([lost.clone()]));

        state.start_repair(&ctx, &preview);
        finish(&mut state);
        let results = state.results().unwrap().clone();
        assert_eq!(results.repaired.len(), 3);
        assert_eq!(
            std::fs::read_link(&lost).unwrap(),
            elsewhere.join("Lost.st")
        );
        assert_eq!(
            results.skipped,
            [(beside.clone(), "not needed".to_string())],
            "the one not chosen is left alone"
        );
        // One Undo puts the chosen one back with the others.
        state.start_undo(&ctx, results.receipt.unwrap());
        finish(&mut state);
        assert!(!lost.exists() && std::fs::read_link(&lost).is_ok());
    }

    #[test]
    fn the_preview_shows_name_only_links_apart_and_unticked() {
        let s = scene(1);
        let mut preview = s.preview.clone();
        preview.by_name.push(Proposed {
            link: s.games.join("Lost.st"),
            now: "/old/Lost.st".into(),
            new_target: "/elsewhere/Lost.st".into(),
            found: None,
        });
        let mut state = State::with_records(s.records.clone());
        let ctx = egui::Context::default();
        let mut strings = Vec::new();
        for _ in 0..2 {
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1600.0, 900.0),
                    )),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default()
                        .show(ctx, |ui| name_only(ui, &mut state, &preview));
                },
            );
            strings = crate::gui_v2::tests::text(&output);
        }
        let shown = strings.join("\n");
        for wanted in [
            "Only a file of the same name was found",
            "none of these is chosen for you",
            "/elsewhere/Lost.st",
            "Name only",
        ] {
            assert!(shown.contains(wanted), "{wanted}: {shown}");
        }
        assert!(state.chosen.is_empty(), "looking at it ticks nothing");
    }
}
