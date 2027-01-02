//! Check Games: "Saved results that need checking again".
//!
//! A saved catalogue result only counts while EmuWiz can show it still
//! describes the file that is there now. This card lists the saved results
//! that no longer do (saved before that proof was recorded, the file changed,
//! the catalogue changed), says why, and can check those games again.
//!
//! Listing reads saved rows and file details only. A check reads the game
//! files and saves results one bounded set at a time through the core
//! re-check engine, so stopping (or closing EmuWiz) keeps every finished set
//! and "Continue" picks up the rest. Nothing here upgrades a saved result
//! without reading the game again, and nothing here promises that a verified
//! game will run in an emulator.
use archivefs_core::SavedDatEvidenceStatus;
use archivefs_core::dat::library_verification::VerificationFindingKind;
use archivefs_core::dat::reaudit::{
    ReauditBlock, ReauditCatalogues, ReauditLimits, ReauditPlan, ReauditProgress, ReauditReport,
    ReauditStop, plan_reaudit, plan_reaudit_with_remote, run_reaudit,
};
use archivefs_core::dat::sources::audit_run::DatAuditProgress;
use archivefs_core::safe_read::TrustedRoots;
use eframe::egui;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};

#[cfg(test)]
#[path = "saved_recheck_tests.rs"]
pub(super) mod tests;

pub(super) const TITLE: &str = "Saved results that need checking again";
pub(super) const NOT_A_PROMISE: &str = "Verified means the file matches its catalogue entry exactly. It does not promise that an emulator will run it.";

// One message per listing or pass, never queued in bulk: the size
// difference between variants costs nothing.
#[allow(clippy::large_enum_variant)]
pub(super) enum Message {
    Plan(Result<ReauditPlan, String>),
    Progress(ReauditProgress),
    Done(Result<ReauditReport, String>, Arc<ReauditPlan>),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Running {
    pub done: usize,
    pub planned: usize,
    pub verified: usize,
    pub no_match: usize,
    pub need_choice: usize,
    pub not_checked: usize,
    pub line: String,
    pub stopping: bool,
}

#[derive(Default)]
pub(super) enum Stage {
    /// Nothing listed yet; listing starts when the card is first shown.
    #[default]
    NotLoaded,
    Listing,
    Listed(Arc<ReauditPlan>),
    /// The person asked to start; this is the confirmation.
    Confirm(Arc<ReauditPlan>),
    Running(Running),
    /// The report, with the plan that was run (for the totals).
    Finished(Box<ReauditReport>, Arc<ReauditPlan>),
    CouldNotComplete(String),
    /// The library could not be read (it may be being checked or repaired);
    /// the technical reason. Listed again by itself when the library loads.
    LibraryAway(String),
}

#[derive(Default)]
pub(super) struct State {
    pub stage: Stage,
    receiver: Option<Receiver<Message>>,
    cancel: Option<Arc<AtomicBool>>,
    /// New evidence was saved: the library must be read again.
    saved: bool,
    /// The list being made may have read the results as they were before.
    list_again: bool,
    /// The "Technical details" under the plain sentence are open.
    pub(super) details: bool,
}

/// A profile that has not scanned yet has no saved results: an empty plan
/// (so no card), not "could not be listed". A library that may have existed
/// keeps the real error.
fn plan_when_never_scanned(database: &std::path::Path) -> Option<ReauditPlan> {
    (archivefs_core::library_absence(database) == archivefs_core::LibraryAbsence::NeverCreated)
        .then(ReauditPlan::default)
}

pub(super) fn reason_text(status: SavedDatEvidenceStatus) -> &'static str {
    match status {
        SavedDatEvidenceStatus::Current => "backed by a current check",
        SavedDatEvidenceStatus::MissingProof => {
            "saved before EmuWiz recorded which file and catalogue were checked"
        }
        SavedDatEvidenceStatus::FileChanged => "the file changed after it was checked",
        SavedDatEvidenceStatus::ContentUnconfirmed => {
            "its storage cannot show whether the file changed after the check"
        }
        SavedDatEvidenceStatus::FileUnavailable => {
            "the file is missing or its drive is not connected"
        }
        SavedDatEvidenceStatus::CatalogueChanged => "the catalogue changed after the check",
        SavedDatEvidenceStatus::CatalogueUnavailable => "the catalogue is not available",
        SavedDatEvidenceStatus::DoesNotApply => "the saved result is not about this game",
        SavedDatEvidenceStatus::OlderRevision => "verified by an earlier revision of its catalogue",
        SavedDatEvidenceStatus::OlderRevisionUnconfirmed => {
            "matched before, by an earlier revision of its catalogue"
        }
    }
}

pub(super) fn block_text(block: ReauditBlock) -> &'static str {
    match block {
        ReauditBlock::CatalogueUnavailable => {
            "their catalogue is switched off, removed, without a system or a folder of several files (see DAT Catalogues)"
        }
        ReauditBlock::SystemUnknown => "the game's system is not known (set it on Game Details)",
        ReauditBlock::FileUnavailable => "the file is missing or its drive is not connected",
        ReauditBlock::DoesNotApply => {
            "the saved result came from a catalogue for another system, so there is nothing to check"
        }
        ReauditBlock::LeftOutOfThisRun => "left out of this run",
        ReauditBlock::AsksAllLists => {
            "verified by an earlier revision of its catalogue; checked by itself with all the catalogues of its system"
        }
        ReauditBlock::RemoteStorage => {
            "it is on network or archive-mounted storage, which a re-check of many games does not read (check it from its own page)"
        }
    }
}

fn size_text(bytes: u64) -> String {
    let gib = bytes as f64 / (1u64 << 30) as f64;
    if gib >= 1.0 {
        format!("{gib:.1} GiB")
    } else {
        format!("{:.0} MiB", bytes as f64 / (1u64 << 20) as f64)
    }
}

fn count(n: usize) -> String {
    super::job_card::count(n as u64)
}

fn games(n: usize) -> String {
    format!("{} game{}", count(n), if n == 1 { "" } else { "s" })
}

/// Groups reasons with their counts, most common first.
pub(super) fn grouped<'a>(reasons: impl Iterator<Item = &'a str>) -> Vec<(String, usize)> {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for reason in reasons {
        *counts.entry(reason).or_insert(0) += 1;
    }
    let mut rows: Vec<_> = counts
        .into_iter()
        .map(|(reason, n)| (reason.to_string(), n))
        .collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    rows
}

fn file_name(path: &std::path::Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

impl State {
    pub(super) fn busy(&self) -> bool {
        self.receiver.is_some()
    }

    /// Whether new evidence was saved since this was last asked.
    pub(super) fn take_saved(&mut self) -> bool {
        std::mem::take(&mut self.saved)
    }

    fn start(
        &mut self,
        stage: Stage,
        job: impl FnOnce(Sender<Message>, Arc<AtomicBool>) + Send + 'static,
    ) {
        let (sender, receiver) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        self.receiver = Some(receiver);
        self.cancel = Some(cancel.clone());
        self.stage = stage;
        crate::gui_v2::backend::spawn_worker(move || job(sender, cancel));
    }

    /// Lists what needs checking again, with `list` run on a worker.
    pub(super) fn list_with(
        &mut self,
        list: impl FnOnce() -> Result<ReauditPlan, String> + Send + 'static,
    ) {
        if self.busy() {
            return;
        }
        self.start(Stage::Listing, move |sender, _| {
            let _ = sender.send(Message::Plan(list()));
        });
    }

    pub(super) fn list(&mut self) {
        self.list_scope(false);
    }

    /// Whether a list is there to be shown (test seam).
    #[cfg(test)]
    pub(super) fn has_list(&self) -> bool {
        matches!(self.stage, Stage::Listed(_))
    }

    /// Saved results may have changed (carried over to updated lists, or saved
    /// by another check): a list made before that would offer to check games
    /// whose results hold. It is made again when the card is next shown.
    pub(super) fn results_changed(&mut self) {
        match self.stage {
            Stage::Listing => self.list_again = true,
            Stage::Listed(_) | Stage::Confirm(_) => self.stage = Stage::NotLoaded,
            _ => {}
        }
    }

    /// `include_remote` also lists the games on network and archive-mounted
    /// storage; their number and size are confirmed before any is read.
    fn list_scope(&mut self, include_remote: bool) {
        self.list_with(move || {
            let database = archivefs_core::default_database_path().map_err(|e| e.to_string())?;
            if let Some(nothing) = plan_when_never_scanned(&database) {
                return Ok(nothing);
            }
            let catalogues = ReauditCatalogues::load_default()?.configured();
            if include_remote {
                plan_reaudit_with_remote(&database, &catalogues)
            } else {
                plan_reaudit(&database, &catalogues)
            }
        });
    }

    /// Checks exactly the confirmed plan, with `run` on a worker.
    pub(super) fn run_with(
        &mut self,
        plan: Arc<ReauditPlan>,
        run: impl FnOnce(
            &ReauditPlan,
            &AtomicBool,
            &dyn Fn(ReauditProgress),
        ) -> Result<ReauditReport, String>
        + Send
        + 'static,
    ) {
        if self.busy() {
            return;
        }
        let running = Running {
            planned: plan.games(),
            line: "Getting ready…".into(),
            ..Default::default()
        };
        self.start(Stage::Running(running), move |sender, cancel| {
            let progress = sender.clone();
            let result = run(&plan, &cancel, &move |p| {
                let _ = progress.send(Message::Progress(p));
            });
            let _ = sender.send(Message::Done(result, plan));
        });
    }

    fn run(&mut self, plan: Arc<ReauditPlan>) {
        self.run_with(plan, |plan, cancel, progress| {
            let database = archivefs_core::default_database_path().map_err(|e| e.to_string())?;
            let catalogues = ReauditCatalogues::load_default()?;
            let configured = catalogues.configured();
            let trusted = archivefs_core::Config::load_default()
                .ok()
                .as_ref()
                .map(TrustedRoots::from_config)
                .unwrap_or_else(TrustedRoots::none);
            run_reaudit(
                &database,
                plan,
                &|source_id| catalogues.resolve_in(&configured, source_id),
                &trusted,
                cancel,
                ReauditLimits::default(),
                progress,
            )
        });
    }

    /// Asks the running check to stop. The set it is on is finished and saved
    /// first, as far as it ends within a few seconds.
    pub(super) fn stop(&mut self) {
        if let (Some(cancel), Stage::Running(running)) = (&self.cancel, &mut self.stage) {
            cancel.store(true, Ordering::Relaxed);
            running.stopping = true;
        }
    }

    /// The list could not be made because the library could not be read: it is
    /// made again when the library loads.
    pub(super) fn waits_for_library(&self) -> bool {
        matches!(self.stage, Stage::LibraryAway(_))
    }

    pub(super) fn poll(&mut self) {
        loop {
            let message = match self.receiver.as_ref().map(Receiver::try_recv) {
                Some(Ok(message)) => message,
                Some(Err(TryRecvError::Empty)) | None => return,
                Some(Err(TryRecvError::Disconnected)) => {
                    self.receiver = None;
                    self.cancel = None;
                    if matches!(self.stage, Stage::Listing | Stage::Running(_)) {
                        // Finished sets are in the library whatever happened.
                        self.saved = true;
                        self.stage = Stage::CouldNotComplete(
                            "The check stopped unexpectedly. Sets that had finished are saved; nothing else was confirmed.".into(),
                        );
                    }
                    return;
                }
            };
            match message {
                Message::Plan(result) => {
                    self.receiver = None;
                    self.cancel = None;
                    if std::mem::take(&mut self.list_again) {
                        self.stage = Stage::NotLoaded;
                        return;
                    }
                    self.stage = match result {
                        Ok(plan) => Stage::Listed(Arc::new(plan)),
                        Err(error) if error.starts_with("database error") => {
                            Stage::LibraryAway(error)
                        }
                        Err(error) => Stage::CouldNotComplete(format!(
                            "The saved results could not be listed: {error} Nothing was checked."
                        )),
                    };
                }
                Message::Progress(progress) => {
                    let Stage::Running(running) = &mut self.stage else {
                        continue;
                    };
                    match progress {
                        ReauditProgress::SetStarted {
                            platform,
                            games: n,
                            done,
                            planned,
                            ..
                        } => {
                            running.done = done;
                            running.planned = planned;
                            running.line = format!(
                                "Reading {} {} games…",
                                count(n),
                                archivefs_core::platform::display_name_for(&platform)
                            );
                        }
                        ReauditProgress::Audit(DatAuditProgress::Hashing { file_name, .. }) => {
                            running.line = format!("Reading {file_name}…");
                        }
                        ReauditProgress::Audit(_) => {}
                        ReauditProgress::SetSaved {
                            verified,
                            no_match,
                            ambiguous,
                            not_checked,
                        } => {
                            running.verified += verified;
                            running.no_match += no_match;
                            running.need_choice += ambiguous;
                            running.not_checked += not_checked;
                            running.done += verified + no_match + ambiguous + not_checked;
                            running.line = "Saved this set.".into();
                        }
                        ReauditProgress::SetNotSaved { reason, retrying } => {
                            running.line = if retrying {
                                format!("A set was not saved ({reason}). Trying it again…")
                            } else {
                                format!("A set was not saved: {reason}")
                            };
                        }
                        ReauditProgress::CatalogueOfSet {
                            index,
                            of,
                            catalogue,
                        } => {
                            running.line = format!("Catalogue {index} of {of}: {catalogue}");
                        }
                    }
                }
                Message::Done(result, plan) => {
                    self.receiver = None;
                    self.cancel = None;
                    self.stage = match result {
                        Ok(report) => {
                            self.saved = report.saved > 0;
                            Stage::Finished(Box::new(report), plan)
                        }
                        Err(error) => Stage::CouldNotComplete(error),
                    };
                }
            }
        }
    }

    /// The card. Every action it offers is its own, except opening Home (where
    /// an unreadable library is repaired): then it returns true.
    pub(super) fn show(&mut self, ui: &mut egui::Ui) -> bool {
        // Listing reads the person's own library and catalogues, so a test
        // that merely draws the page never starts it; tests list explicitly.
        if matches!(self.stage, Stage::NotLoaded) && !cfg!(test) {
            self.list();
        }
        if self.busy() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(200));
        }
        // Nothing to check and nothing waiting: no card. Old results that do
        // not apply to their game are mentioned in one line, not as a task.
        if let Stage::Listed(plan) = &self.stage
            && plan.games() == 0
            && plan.skipped() == 0
        {
            if plan.not_applicable() > 0 {
                ui.label(format!(
                    "Every saved catalogue result that can be checked is backed by a current check. {} older result{} not apply to their game (they came from another system's catalogue) and are kept as they are.",
                    count(plan.not_applicable()),
                    if plan.not_applicable() == 1 { " does" } else { "s do" }
                ));
            }
            return false;
        }
        if matches!(self.stage, Stage::NotLoaded | Stage::Listing) {
            return false;
        }
        let mut next: Option<Stage> = None;
        let mut start: Option<Arc<ReauditPlan>> = None;
        let mut relist = None;
        let mut stop = false;
        let mut go_home = false;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(crate::ui::theme::card_title(TITLE));
            match &self.stage {
                Stage::NotLoaded | Stage::Listing => {}
                Stage::Listed(plan) => {
                    ui.label(plain_line(plan));
                    let header = egui::CollapsingHeader::new("Technical details")
                        .open(Some(self.details))
                        .show(ui, |ui| show_plan(ui, plan));
                    if header.header_response.clicked() {
                        self.details = !self.details;
                    }
                    if plan.games() > 0
                        && super::pages::primary(ui, &format!("Check {} again", games(plan.games())))
                    {
                        next = Some(Stage::Confirm(plan.clone()));
                    }
                    let remote = plan.remote_skipped();
                    if remote.games > 0
                        && ui
                            .button(format!(
                                "Include the {} on network or archive-mounted storage…",
                                games(remote.games)
                            ))
                            .clicked()
                    {
                        relist = Some(true);
                    }
                    if plan.remote_included().games > 0
                        && ui.button("Leave out network and archive-mounted storage").clicked()
                    {
                        relist = Some(false);
                    }
                }
                Stage::Confirm(plan) => {
                    ui.label(format!(
                        "This reads {} ({} by recorded size) and compares each with its catalogue. Game files are only read, never changed.",
                        games(plan.games()),
                        size_text(plan.bytes())
                    ));
                    let remote = plan.remote_included();
                    if remote.games > 0 {
                        ui.strong(format!(
                            "{} of them ({}) are on network or archive-mounted storage. Reading them can take long and download about that much.",
                            games(remote.games),
                            remote.size_text()
                        ));
                    }
                    ui.label("Results are saved to the library a set at a time. You can stop at any point: every finished set stays saved, the games being read are finished first, and Continue checks the rest later.");
                    ui.label("A saved match that no longer matches its file will be replaced by what the file is now; the earlier result is kept for the record.");
                    ui.label(NOT_A_PROMISE);
                    ui.horizontal(|ui| {
                        let start_label = if remote.games > 0 {
                            format!("Start checking, reading {}", remote.size_text())
                        } else {
                            "Start checking".to_string()
                        };
                        if super::pages::primary(ui, &start_label) {
                            start = Some(plan.clone());
                        }
                        if ui.button("Not now").clicked() {
                            next = Some(Stage::Listed(plan.clone()));
                        }
                    });
                }
                Stage::Running(running) => {
                    ui.label(format!(
                        "Working… {} of {} checked",
                        count(running.done.min(running.planned)),
                        count(running.planned)
                    ));
                    ui.add(
                        egui::ProgressBar::new(if running.planned == 0 {
                            0.0
                        } else {
                            running.done.min(running.planned) as f32 / running.planned as f32
                        })
                        .desired_width(ui.available_width().min(420.0)),
                    );
                    ui.label(format!(
                        "{} verified · {} no match · {} need your choice · {} not checked",
                        count(running.verified),
                        count(running.no_match),
                        count(running.need_choice),
                        count(running.not_checked)
                    ));
                    ui.label(&running.line);
                    if running.stopping {
                        ui.label("Stopping. The set being read is not saved; every finished set is.");
                    } else if ui.button("Stop").clicked() {
                        stop = true;
                    }
                }
                Stage::Finished(report, plan) => {
                    show_report(ui, report, plan);
                    let unfinished = report.stopped.is_some() || report.not_reached > 0;
                    if unfinished {
                        if super::pages::primary(ui, "Continue") {
                            relist = Some(false);
                        }
                    } else if ui.button("Look again").clicked() {
                        relist = Some(false);
                    }
                }
                Stage::LibraryAway(error) => {
                    ui.label("Your library cannot be read right now. EmuWiz may still be checking it, or it needs a repair, which Home offers. This list follows by itself when the library is back.");
                    ui.horizontal(|ui| {
                        go_home = super::pages::primary(ui, "Open Home");
                        if ui.button("Look again").clicked() {
                            relist = Some(false);
                        }
                    });
                    ui.collapsing("Details", |ui| ui.label(error));
                }
                Stage::CouldNotComplete(error) => {
                    ui.label(format!("Could not complete. {error}"));
                    if ui.button("Look again").clicked() {
                        relist = Some(false);
                    }
                }
            }
        });
        if stop {
            self.stop();
        }
        if let Some(stage) = next {
            self.stage = stage;
        }
        if let Some(plan) = start {
            self.run(plan);
        }
        if let Some(include_remote) = relist {
            self.list_scope(include_remote);
        }
        go_home
    }
}

/// The four groups every saved result falls into, each exactly one of them.
fn show_groups(ui: &mut egui::Ui, plan: &ReauditPlan) {
    let tally = plan.tally();
    ui.label(format!(
        "{} saved catalogue result{} in this library:",
        count(tally.saved_results),
        if tally.saved_results == 1 { "" } else { "s" }
    ));
    ui.label(format!(
        "• {} can be checked again (they lost their proof; the game has to be read)",
        count(tally.eligible)
    ));
    ui.label(format!(
        "• {} already backed by a current check (not read again)",
        count(tally.current)
    ));
    ui.label(format!(
        "• {} cannot be checked now",
        count(tally.skipped - tally.skipped_remote)
    ));
    if tally.skipped_remote > 0 {
        ui.label(format!(
            "• {} skipped: on network or archive-mounted storage ({}), not read. Neither failed nor unmatched; check one from its own page, or include them",
            count(tally.skipped_remote),
            plan.remote_skipped().size_text()
        ));
    }
    ui.label(format!(
        "• {} do not apply to their game (old results from another system's catalogue; kept as they are, nothing to check)",
        count(tally.not_applicable)
    ));
}

/// The one sentence a person needs; the counts and reasons sit under
/// "Technical details".
fn plain_line(plan: &ReauditPlan) -> String {
    match plan.games() {
        0 => "Nothing needs checking again right now.".to_string(),
        1 => "1 saved check is out of date; press Check again.".to_string(),
        n => format!(
            "{} saved checks are out of date; press Check again.",
            count(n)
        ),
    }
}

fn show_plan(ui: &mut egui::Ui, plan: &ReauditPlan) {
    show_groups(ui, plan);
    if plan.games() > 0 {
        ui.label(format!(
            "Until checked again, EmuWiz treats {} as not verified. Why they lost their proof:",
            if plan.games() == 1 {
                "that game"
            } else {
                "those games"
            },
        ));
        for (status, n) in plan.by_status() {
            ui.label(format!("• {}: {}", count(n), reason_text(status)));
        }
        for group in &plan.groups {
            ui.label(format!(
                "  {} {} {} against {}",
                count(group.items.len()),
                archivefs_core::platform::display_name_for(&group.platform),
                if group.items.len() == 1 {
                    "game"
                } else {
                    "games"
                },
                group.catalogue_name
            ));
        }
    }
    let mut blocks: BTreeMap<ReauditBlock, usize> = BTreeMap::new();
    for blocked in plan.blocked.iter().filter(|blocked| {
        !matches!(
            blocked.block,
            ReauditBlock::DoesNotApply | ReauditBlock::RemoteStorage
        )
    }) {
        *blocks.entry(blocked.block).or_insert(0) += 1;
    }
    if !blocks.is_empty() {
        ui.label("Cannot be checked now:");
        for (block, n) in blocks {
            ui.label(format!("• {}: {}", count(n), block_text(block)));
        }
    }
}

fn show_report(ui: &mut egui::Ui, report: &ReauditReport, plan: &ReauditPlan) {
    let stopped = match &report.stopped {
        None => None,
        Some(ReauditStop::Cancelled) => Some("You stopped the check.".to_string()),
        Some(ReauditStop::Interrupted(reason)) => Some(format!("The check stopped: {reason}")),
    };
    ui.strong(if stopped.is_some() || report.not_reached > 0 {
        "Partly completed"
    } else {
        "Checked again"
    });
    let tally = report.tally(plan);
    ui.label(format!(
        "Of {} that could be checked: {} completed ({} verified · {} no match · {} need your choice) · {} not checked · {} not reached",
        count(tally.eligible),
        count(tally.completed),
        count(tally.verified),
        count(tally.no_match),
        count(tally.need_choice),
        count(tally.failed),
        count(tally.not_reached)
    ));
    let remote = if tally.skipped_remote > 0 {
        format!(
            "{} skipped on network or archive-mounted storage (not read) · ",
            count(tally.skipped_remote)
        )
    } else {
        String::new()
    };
    ui.label(format!(
        "Not part of this check: {} already current · {} cannot be checked now · {remote}{} do not apply to their game (kept as they are)",
        count(tally.current),
        count(tally.skipped - tally.skipped_remote),
        count(tally.not_applicable)
    ));
    if let Some(stopped) = stopped {
        ui.label(format!(
            "{stopped} {} not reached. Every finished set is saved.",
            games(report.not_reached)
        ));
    }
    if !report.contradictions.is_empty() {
        ui.label(format!(
            "{} saved match{} no longer the file that is there now. The earlier result is kept for the record:",
            count(report.contradictions.len()),
            if report.contradictions.len() == 1 { " is" } else { "es are" }
        ));
        for item in report.contradictions.iter().take(5) {
            ui.label(format!(
                "• {}: now {}",
                file_name(&item.path),
                match item.now {
                    VerificationFindingKind::Verified => "verified",
                    VerificationFindingKind::NoMatch => "no match in the catalogue",
                    VerificationFindingKind::Ambiguous => "more than one possible match",
                }
            ));
        }
        if report.contradictions.len() > 5 {
            ui.label(format!(
                "  and {} more",
                count(report.contradictions.len() - 5)
            ));
        }
    }
    if !report.not_checked.is_empty() {
        ui.label(format!(
            "{} not checked. They stay as they were and will be listed again:",
            games(report.not_checked.len())
        ));
        for (reason, n) in grouped(report.not_checked.iter().map(|note| note.reason.as_str()))
            .into_iter()
            .take(6)
        {
            let example = report
                .not_checked
                .iter()
                .find(|note| note.reason == reason)
                .map(|note| file_name(&note.path))
                .unwrap_or_default();
            ui.label(format!("• {}: {reason} (for example {example})", count(n)));
        }
    }
    for warning in &report.warnings {
        ui.label(format!("Note: {warning}"));
    }
    ui.label(NOT_A_PROMISE);
}
