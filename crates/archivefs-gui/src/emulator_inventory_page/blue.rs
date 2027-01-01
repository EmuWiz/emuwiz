//! Blue's front end for the existing emulator update workflow.
//!
//! This module adds no update logic.  Every decision, check and file operation is
//! made by `archivefs_core::emulator_update` (`check_updates`,
//! `plan_staged_update`, `execute_staged_update`, `rollback_staged_update`,
//! `recover_update`).  What Blue adds is presentation (availability, preview,
//! typed confirmation, progress, Undo) and a background worker so network and
//! file work never freezes the window.  Results are applied through the same
//! `finish_*` functions Gold uses, so state transitions are identical.

use super::discovery_roots;
use super::{
    EmulatorInventoryPageState, UpdateReview, channel_label, eligibility_label,
    installation_type_label, rollback_confirmation_phrase, update_artifact,
    update_confirmation_phrase, update_status_label,
};
use archivefs_core::emulator_inventory;
use archivefs_core::emulator_inventory::EmulatorInstallation;
use archivefs_core::emulator_update::{
    self, HttpsUpdateDownloader, OfficialMetadataProvider, QuiescenceEvidence, UpdateArtifact,
    UpdateDownloader, UpdateExecutionEligibility, UpdateExecutionError, UpdateJournal,
    UpdateRecordEntry, UpdateReport, UpdateResult, UpdateStatus, execute_staged_update,
    plan_staged_update, probe_executable_quiescence, probe_update_quiescence, recover_update,
    rollback_staged_update,
};
use archivefs_core::emulator_update_centre as update_centre;
use eframe::egui;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};

mod maintenance;
use archivefs_core::emulator_maintenance::{FlatpakUpdateRecord, MaintenancePrefs, PlannedUpdate};

/// Everything that touches the network or the process table.  The live
/// implementation is the only one used outside tests; tests substitute
/// disposable fixtures.  No method can relax a core check: the core still
/// validates the plan, artifact checksum, quiescence and filesystem identity.
pub(super) trait UpdateBackend: Send + Sync {
    fn check(&self, installations: &[EmulatorInstallation]) -> UpdateReport;
    /// Completes a discovered inventory (package ownership, Flatpak and
    /// AppImage versions). Runs on the worker, never on the window thread.
    fn resolve(&self, _inventory: &mut archivefs_core::emulator_inventory::EmulatorInventory) {}
    /// How each pending update would be applied. Runs on the worker.
    fn plan(
        &self,
        _installations: &[EmulatorInstallation],
        _report: &UpdateReport,
    ) -> Vec<PlannedUpdate> {
        Vec::new()
    }
    fn artifact(
        &self,
        installation: &EmulatorInstallation,
        update: &UpdateResult,
    ) -> Result<UpdateArtifact, String>;
    fn downloader(&self) -> Box<dyn UpdateDownloader + Send>;
    fn apply_quiescence(&self, tracked: bool, executable: &Path) -> QuiescenceEvidence;
    fn journal_quiescence(&self, tracked: bool, journal: &UpdateJournal) -> QuiescenceEvidence;
    /// Roots to look in for saved update records on first open; `None` uses
    /// the remembered installation roots and PATH. Tests substitute a
    /// disposable root.
    fn record_roots(&self) -> Option<Vec<PathBuf>> {
        None
    }
}

struct LiveBackend;

impl UpdateBackend for LiveBackend {
    fn resolve(&self, inventory: &mut archivefs_core::emulator_inventory::EmulatorInventory) {
        archivefs_core::emulator_resolve::enrich_inventory(inventory);
    }
    fn plan(
        &self,
        installations: &[EmulatorInstallation],
        report: &UpdateReport,
    ) -> Vec<PlannedUpdate> {
        let rows: Vec<_> = report
            .results
            .iter()
            .filter_map(|r| {
                let i = installations
                    .iter()
                    .find(|i| i.executable_path == r.executable_path)?;
                Some(update_centre::row_for(i, r.clone()))
            })
            .collect();
        let prefs = MaintenancePrefs::default_path()
            .map(|p| MaintenancePrefs::load(&p))
            .unwrap_or_default();
        archivefs_core::emulator_maintenance::bulk_update_plan(&rows, &prefs)
    }
    fn check(&self, installations: &[EmulatorInstallation]) -> UpdateReport {
        emulator_update::check_updates(installations, &mut OfficialMetadataProvider::default())
    }
    fn artifact(
        &self,
        installation: &EmulatorInstallation,
        update: &UpdateResult,
    ) -> Result<UpdateArtifact, String> {
        update_artifact(installation, update)
    }
    fn downloader(&self) -> Box<dyn UpdateDownloader + Send> {
        Box::new(HttpsUpdateDownloader::default())
    }
    fn apply_quiescence(&self, tracked: bool, executable: &Path) -> QuiescenceEvidence {
        QuiescenceEvidence::from_tracked_flag(tracked)
            .combine(probe_executable_quiescence(executable))
    }
    fn journal_quiescence(&self, tracked: bool, journal: &UpdateJournal) -> QuiescenceEvidence {
        QuiescenceEvidence::from_tracked_flag(tracked).combine(probe_update_quiescence(journal))
    }
}

type Phase = Arc<Mutex<&'static str>>;

/// Reports the download/verify phases to the progress line.
struct PhaseDownloader {
    inner: Box<dyn UpdateDownloader + Send>,
    phase: Phase,
    watch: archivefs_core::emulator_update::DownloadWatch,
}

impl UpdateDownloader for PhaseDownloader {
    fn download(
        &mut self,
        url: &str,
        destination: &mut std::fs::File,
    ) -> Result<(), UpdateExecutionError> {
        set_phase(
            &self.phase,
            "Downloading the update from its published source…",
        );
        self.inner.watch(self.watch.clone());
        let result = self.inner.download(url, destination);
        set_phase(
            &self.phase,
            "Download finished. Checking its SHA-256 and replacing the executable…",
        );
        result
    }
}

fn set_phase(phase: &Phase, text: &'static str) {
    if let Ok(mut slot) = phase.lock() {
        *slot = text;
    }
}

enum JobDone {
    Checked(
        UpdateReport,
        Box<archivefs_core::emulator_inventory::EmulatorInventory>,
        Vec<PlannedUpdate>,
        // The Update Centre rows, read from disk once here, never per frame.
        Vec<update_centre::UpdateCentreRow>,
    ),
    /// A maintenance action finished: what to tell the player.
    Maintenance(Result<String, String>),
    AptPreview(Result<maintenance::AptPending, String>),
    AptRollbackPreview(Result<maintenance::AptRollbackPending, String>),
    Prepared(Result<Box<UpdateReview>, String>),
    Applied(Box<Result<UpdateJournal, UpdateExecutionError>>),
    RolledBack(
        Box<UpdateJournal>,
        Box<Result<UpdateJournal, UpdateExecutionError>>,
    ),
    Recovered(Box<Result<UpdateJournal, UpdateExecutionError>>),
}

struct Job {
    phase: Phase,
    rx: mpsc::Receiver<JobDone>,
    /// Installation directory to re-read if the worker dies without reporting.
    root: PathBuf,
}

/// What an update's own return value says, held until a fresh read confirms it.
pub(super) struct UpdatedClaim {
    pub(super) target: PathBuf,
    pub(super) label: String,
    pub(super) old_version: String,
    pub(super) new_version: String,
    pub(super) rollback: PathBuf,
}

#[derive(Default)]
pub(super) struct BlueUpdateState {
    job: Option<Job>,
    /// Live "an EmuWiz-launched emulator is running" flag.  Written every frame
    /// by the app and read by the worker at the moment each quiescence check
    /// runs, so a launch started during a long download is still seen.
    tracked: Arc<AtomicBool>,
    backend: Option<Arc<dyn UpdateBackend>>,
    /// The read of the saved records now under way on a worker, and the
    /// number of the newest read asked for.
    pub(super) records_job: Option<mpsc::Receiver<RecordsRead>>,
    pub(super) records_seq: u64,
    /// A search for the installed emulators was started and no answer has
    /// brought the list yet: the next read must search too, since starting
    /// it drops the one still running.
    pub(super) search_out: bool,
    /// Whether a search still owed may run programs to read versions.
    pub(super) search_may_probe: bool,
    /// The folders the last read looked in, for a search started after it.
    pub(super) last_roots: Vec<PathBuf>,
    /// Folders that did not answer when the records were last read.
    pub(super) silent_folders: Vec<(PathBuf, super::Held)>,
    /// Stopped reads tried again by themselves, and whether the last one ended
    /// for good ("Try again" is then offered).
    pub(super) records_retries: u8,
    pub(super) records_failed: bool,
    /// After an update finished: the Undo review to take from the next read.
    pub(super) undo_review_wanted: Option<PathBuf>,
    /// An update the route reports as done: "Updated" is said only after the
    /// next fresh read of that installation shows the new version.
    pub(super) updated_claim: Option<UpdatedClaim>,
    /// An update or Undo changed a program and the emulator cards do not know.
    pub(super) installations_changed: bool,
    /// Saved update records have been read once for this page.
    pub(super) records_loaded: bool,
    /// The review's file facts, read once per review (never per frame):
    /// (transaction, size words, why not).
    review_notes: Option<(String, String, Option<String>)>,
    /// The second step of an update / Undo: the plain question is showing.
    confirm_update: bool,
    /// The last result sentence the player pressed OK on.
    result_seen: Option<String>,
    /// Progress of, and the stop switch for, the running download.
    watch: archivefs_core::emulator_update::DownloadWatch,
    confirm_undo: bool,
    /// Automatic-maintenance preferences, read once and rewritten on change.
    prefs: Option<MaintenancePrefs>,
    /// What each pending update would use, worked out on the worker.
    plan: Vec<PlannedUpdate>,
    /// The Update Centre rows of the last check, built on the worker.
    rows: Vec<update_centre::UpdateCentreRow>,
    /// The newest Undo record per Flatpak.
    flatpak_records: Vec<FlatpakUpdateRecord>,
    /// A package update waiting for the player's confirmation.
    apt_pending: Option<maintenance::AptPending>,
    /// A package roll-back waiting for the player's confirmation, with every
    /// change apt would make.
    apt_rollback_pending: Option<maintenance::AptRollbackPending>,
    /// Package updates that can be rolled back.
    apt_records: Vec<archivefs_core::emulator_maintenance::DistributionUpdateRecord>,
    /// Updates that started and never finished.
    pending: Vec<archivefs_core::emulator_maintenance::PendingFlatpakUpdate>,
    /// The player ticked 'I understand there is no rollback'.
    apt_accept_no_rollback: bool,
}

/// One finished read of the saved update records.
pub(super) struct RecordsRead {
    pub(super) number: u64,
    pub(super) records: Vec<UpdateRecordEntry>,
    pub(super) assessment: archivefs_core::emulator_update::RecordAssessment,
    /// Folders that did not answer in time: their records are not known.
    pub(super) silent: Vec<(PathBuf, super::Held)>,
    /// The emulators the worker found, when it searched for them.
    pub(super) inventory: Option<emulator_inventory::EmulatorInventory>,
}

/// What the user asked for during one frame; applied after drawing.
enum Intent {
    Check,
    Review(Box<(EmulatorInstallation, UpdateResult)>),
    CloseReview,
    Apply,
    ReviewUndo(PathBuf),
    Undo,
    Recover(PathBuf, Box<UpdateJournal>),
    Maint(maintenance::MaintIntent),
    ReadAgain,
}

impl EmulatorInventoryPageState {
    fn backend(&self) -> Arc<dyn UpdateBackend> {
        self.blue
            .backend
            .clone()
            .unwrap_or_else(|| Arc::new(LiveBackend))
    }

    /// Per-frame hook from the app: keeps the live running flag current and
    /// collects any finished operation even when the page is not on screen.
    pub(crate) fn sync_blue(&mut self, emulator_running: bool) {
        self.set_tracked(emulator_running);
        self.poll_records();
        self.poll_blue();
    }

    fn set_tracked(&mut self, running: bool) {
        self.tracked_running = running;
        self.blue.tracked.store(running, Ordering::SeqCst);
    }

    #[cfg(test)]
    pub(crate) fn blue_busy(&self) -> bool {
        self.blue.job.is_some()
    }

    fn spawn<F>(&mut self, ctx: &egui::Context, root: PathBuf, first_phase: &'static str, work: F)
    where
        F: FnOnce(Phase) -> JobDone + Send + 'static,
    {
        if self.blue.job.is_some() {
            return;
        }
        let phase: Phase = Arc::new(Mutex::new(first_phase));
        let (tx, rx) = mpsc::channel();
        let worker_phase = phase.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let done = work(worker_phase);
            let _ = tx.send(done);
            ctx.request_repaint();
        });
        self.blue.job = Some(Job { phase, rx, root });
    }

    /// Collects a finished operation, if any.  Returns true while one is running.
    pub(crate) fn poll_blue(&mut self) -> bool {
        let Some(job) = &self.blue.job else {
            return false;
        };
        let done = match job.rx.try_recv() {
            Ok(done) => done,
            Err(mpsc::TryRecvError::Empty) => return true,
            Err(mpsc::TryRecvError::Disconnected) => {
                // The worker died without reporting: the disk may have changed.
                let root = job.root.clone();
                self.blue.job = None;
                if root.as_os_str().is_empty() {
                    // A read-only Check owns no installation: nothing on disk
                    // can have changed.
                    self.error = Some(
                        "The update check stopped unexpectedly. Nothing was changed; try again."
                            .into(),
                    );
                    return false;
                }
                self.reload_after_failed_operation(&root);
                self.feedback = None;
                self.error = Some(
                    "The update worker stopped unexpectedly. Saved update records were re-read; check \"Interrupted or unreadable update records\" before trying again."
                        .into(),
                );
                return false;
            }
        };
        let root = job.root.clone();
        self.blue.job = None;
        match done {
            JobDone::Checked(report, resolved, plan, rows) => {
                self.inventory = Some(*resolved);
                self.blue.plan = plan;
                self.blue.rows = rows;
                self.note_check_finished();
                self.error = None;
                self.feedback = None;
                // A preview was built from the previous check; never keep it
                // (or its typed confirmation) next to fresh results.
                self.review = None;
                self.confirmation.clear();
                self.update_report = Some(report);
            }
            JobDone::Prepared(Ok(review)) => {
                self.error = None;
                self.confirmation.clear();
                self.review = Some(*review);
            }
            JobDone::Maintenance(result) => self.finish_maintenance(result),
            JobDone::AptPreview(result) => self.finish_apt_preview(result),
            JobDone::AptRollbackPreview(result) => self.finish_apt_rollback_preview(result),
            JobDone::Prepared(Err(message)) => {
                self.review = None;
                self.error = Some(message);
            }
            JobDone::Applied(result) => self.finish_apply(&root, *result),
            JobDone::RolledBack(journal, result) => self.finish_rollback(&journal, *result),
            JobDone::Recovered(result) => {
                self.feedback = None;
                self.finish_recover(*result);
            }
        }
        false
    }

    /// Saved update records (an interrupted update needing recovery, and
    /// Undo) are shown from the first open, without "Check for emulator
    /// updates": a read-only discovery that contacts no release source and
    /// runs no emulator. The inventory is left for Check, which probes
    /// versions.
    fn ensure_records_loaded(&mut self) {
        if self.blue.records_loaded {
            return;
        }
        self.blue.records_loaded = true;
        self.refresh_maintenance_records();
        if self.inventory.is_some() {
            return;
        }
        let roots = match self.backend().record_roots() {
            Some(roots) => Ok(roots),
            None => discovery_roots(),
        };
        match roots {
            Ok(roots) => {
                self.start_records_read(super::InventorySource::ReadOnly, roots);
                #[cfg(test)]
                self.wait_for_records();
            }
            Err(e) => {
                self.error = Some(format!("Update recovery discovery needs review: {e}"));
            }
        }
    }

    fn start_check(&mut self, ctx: &egui::Context) {
        // No list yet: the search runs inside the job, never here.
        let known = self.inventory.clone();
        let backend = self.backend();
        // Each install follows the release channel the person chose for it
        // (stable, beta, nightly...), if any; otherwise its own.
        let prefs = archivefs_core::emulator_channel_prefs::ChannelPrefs::default_path()
            .map(|path| archivefs_core::emulator_channel_prefs::ChannelPrefs::load(&path))
            .unwrap_or_default();
        self.spawn(
            ctx,
            PathBuf::new(),
            "Asking each emulator's official release source for its latest version…",
            move |_| {
                let inventory =
                    known.unwrap_or_else(emulator_inventory::discover_installed_emulators);
                let mut resolved = inventory.clone();
                backend.resolve(&mut resolved);
                let mut installations = resolved.installations.clone();
                for installation in &mut installations {
                    installation.channel = prefs.effective(
                        &installation.executable_path.to_string_lossy(),
                        installation.channel,
                    );
                }
                let report = backend.check(&installations);
                let plan = backend.plan(&installations, &report);
                let rows: Vec<_> = report
                    .results
                    .iter()
                    .filter_map(|r| {
                        let i = installations
                            .iter()
                            .find(|i| i.executable_path == r.executable_path)?;
                        Some(update_centre::row_for(i, r.clone()))
                    })
                    .collect();
                JobDone::Checked(report, Box::new(resolved), plan, rows)
            },
        );
    }

    /// For another page's "Update" button: opens this page's centred review for
    /// the emulator at `executable` (the program path of the card). Needs the
    /// last update check; without one it says to check first and changes
    /// nothing. The review window then shows on whatever page is open.
    pub(crate) fn request_update_review(
        &mut self,
        ctx: &egui::Context,
        executable: &Path,
    ) -> Result<(), String> {
        let Some(report) = &self.update_report else {
            return Err("Check for emulator updates first.".into());
        };
        let Some(update) = report
            .results
            .iter()
            .find(|r| r.executable_path == executable && r.status == UpdateStatus::UpdateAvailable)
            .cloned()
        else {
            return Err("No update is known for this program.".into());
        };
        let Some(installation) = self.inventory.as_ref().and_then(|i| {
            i.installations
                .iter()
                .find(|i| i.executable_path == executable)
                .cloned()
        }) else {
            return Err("This program is no longer in the emulator list.".into());
        };
        if self.blue.job.is_some() {
            return Err("EmuWiz is busy with another emulator task.".into());
        }
        self.start_review(ctx, installation, update);
        Ok(())
    }

    fn start_review(
        &mut self,
        ctx: &egui::Context,
        installation: EmulatorInstallation,
        update: UpdateResult,
    ) {
        let backend = self.backend();
        let tracked = self.blue.tracked.clone();
        let root = installation.installation_root.clone();
        self.spawn(
            ctx,
            root,
            "Looking up the official download and its published checksum…",
            move |_| {
                let artifact = match backend.artifact(&installation, &update) {
                    Ok(artifact) => artifact,
                    Err(error) => return JobDone::Prepared(Err(error)),
                };
                let evidence = backend.apply_quiescence(
                    tracked.load(Ordering::SeqCst),
                    &installation.executable_path,
                );
                let plan = plan_staged_update(&installation, &update, artifact, evidence);
                JobDone::Prepared(Ok(Box::new(UpdateReview {
                    installation,
                    update,
                    plan,
                })))
            },
        );
    }

    fn start_apply(&mut self, ctx: &egui::Context) {
        let Some(review) = self.review.clone() else {
            return;
        };
        let expected = update_confirmation_phrase(review.installation.emulator);
        if self.confirmation.trim() != expected {
            self.error = Some(format!("Type {expected} exactly to confirm this update."));
            return;
        }
        if review.plan.eligibility != UpdateExecutionEligibility::Ready {
            self.error = Some(format!("Update is blocked: {:?}.", review.plan.eligibility));
            return;
        }
        let backend = self.backend();
        let tracked = self.blue.tracked.clone();
        let watch = archivefs_core::emulator_update::DownloadWatch::default();
        self.blue.watch = watch.clone();
        // The record lives beside the REAL file (a link's own folder is not
        // where Recover looks for it).
        let root = review.plan.target_path.parent().map_or_else(
            || review.installation.installation_root.clone(),
            Path::to_path_buf,
        );
        self.error = None;
        self.spawn(
            ctx,
            root,
            "Re-checking that the emulator is stopped…",
            move |phase| {
                let target = review.plan.target_path.clone();
                let quiescence = {
                    let backend = backend.clone();
                    // Re-evaluated at apply time and again by the core right
                    // before the executable moves.
                    move || backend.apply_quiescence(tracked.load(Ordering::SeqCst), &target)
                };
                let mut downloader = PhaseDownloader {
                    inner: backend.downloader(),
                    phase,
                    watch,
                };
                JobDone::Applied(Box::new(execute_staged_update(
                    &review.plan,
                    &review.installation,
                    &review.update,
                    quiescence,
                    &mut downloader,
                )))
            },
        );
    }

    fn start_undo(&mut self, ctx: &egui::Context) {
        let Some(journal) = self.review_journal.clone() else {
            return;
        };
        let expected = rollback_confirmation_phrase(journal.emulator);
        if self.rollback_confirmation.trim() != expected {
            self.error = Some(format!("Type {expected} exactly to confirm Undo."));
            return;
        }
        let backend = self.backend();
        let tracked = self.blue.tracked.clone();
        let root = journal
            .target_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        self.error = None;
        self.spawn(
            ctx,
            root,
            "Checking both executables against their recorded hashes and restoring the previous one…",
            move |_| {
                let probe = journal.clone();
                let result =
                    rollback_staged_update(&journal, move || backend.journal_quiescence(tracked.load(Ordering::SeqCst), &probe));
                JobDone::RolledBack(Box::new(journal), Box::new(result))
            },
        );
    }

    fn start_recover(&mut self, ctx: &egui::Context, record: PathBuf, journal: UpdateJournal) {
        let backend = self.backend();
        let tracked = self.blue.tracked.clone();
        let root = journal
            .target_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        self.spawn(
            ctx,
            root,
            "Reconciling the interrupted update from file hashes…",
            move |_| {
                JobDone::Recovered(Box::new(recover_update(&record, move || {
                    backend.journal_quiescence(tracked.load(Ordering::SeqCst), &journal)
                })))
            },
        );
    }

    /// Blue's "Emulator updates" panel.  Returns nothing; all effects go through
    /// the shared state and the background worker.
    pub(crate) fn show_blue(&mut self, ui: &mut egui::Ui, emulator_running: bool) {
        self.set_tracked(emulator_running);
        self.poll_records();
        self.ensure_records_loaded();
        let busy = self.poll_blue();
        let ctx = ui.ctx().clone();
        let mut intent = None;

        ui.heading("Emulator updates");
        ui.label(
            "EmuWiz replaces one standalone emulator program at a time, including an AppImage you downloaded yourself. It takes the update only from the emulator's official release, after the download matches a published SHA-256 and the emulator is proven stopped. It never replaces your own build, or a file another program looks after. Package-manager and Flatpak installs are updated by their own tools.",
        );
        ui.label("The previous program is always kept, and Undo puts it back. Nothing is deleted.");

        if busy {
            let phase = self
                .blue
                .job
                .as_ref()
                .and_then(|job| job.phase.lock().ok().map(|p| *p))
                .unwrap_or("Working…");
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(phase);
            });
            ui.small(
                "Please keep EmuWiz open. Other controls here are paused until this finishes.",
            );
            ctx.request_repaint_after(std::time::Duration::from_millis(150));
        }
        if ui
            .add_enabled(!busy, egui::Button::new("Check for emulator updates"))
            .on_hover_text("Contacts each emulator's official release source. Nothing is changed.")
            .clicked()
        {
            intent = Some(Intent::Check);
        }
        if emulator_running {
            ui.colored_label(
                egui::Color32::from_rgb(235, 178, 76),
                "An EmuWiz-launched emulator is running, so updates are blocked until it is closed.",
            );
        }
        if let Some(error) = &self.error {
            ui.colored_label(egui::Color32::from_rgb(235, 120, 100), error);
        }
        if let Some(feedback) = &self.feedback {
            ui.colored_label(egui::Color32::from_rgb(110, 190, 120), feedback);
        }

        self.blue_maintenance(ui, busy, &mut intent);
        self.blue_availability(ui, busy, &mut intent);
        self.blue_review(ui, busy, &mut intent);
        self.blue_result_window(ui);
        self.blue_undo(ui, busy, &mut intent);
        self.blue_recovery(ui, busy, &mut intent);

        match intent {
            Some(Intent::Check) => self.start_check(&ctx),
            Some(Intent::Review(pair)) => {
                let (installation, update) = *pair;
                self.start_review(&ctx, installation, update)
            }
            Some(Intent::CloseReview) => {
                self.review = None;
                self.blue.confirm_update = false;
                self.confirmation.clear();
            }
            Some(Intent::ReadAgain) => {
                self.blue.records_failed = false;
                self.blue.records_retries = 0;
                self.blue.records_loaded = false;
            }
            Some(Intent::Apply)
                if self.review.as_ref().is_some_and(|review| {
                    self.blue.silent_folders.iter().any(|(folder, _)| {
                        review.plan.target_path.starts_with(folder)
                            || review.installation.installation_root.starts_with(folder)
                    })
                }) =>
            {
                // Only the programs in a folder that does not answer are held
                // back: an earlier unfinished update there cannot be seen.
                self.error = Some(
                    "The folder this emulator is in does not answer, so earlier updates there cannot be checked. Nothing was changed; try again when the drive is back."
                        .into(),
                );
            }
            Some(Intent::Apply | Intent::Undo | Intent::Recover(..) | Intent::ReviewUndo(_))
                if self.records_checking() =>
            {
                // An earlier unfinished update may be among the records still
                // being read: nothing that changes a program starts until the
                // answer is in.
                self.error = Some("Still checking earlier updates. Try again in a moment.".into());
            }
            Some(Intent::Apply) => self.start_apply(&ctx),
            Some(Intent::ReviewUndo(target)) => {
                self.review_undo_for(&target);
                if self.review_journal.is_some() {
                    ctx.data_mut(|data| data.insert_temp(undo_review_opened(), true));
                    ctx.request_repaint();
                }
            }
            Some(Intent::Undo) => self.start_undo(&ctx),
            Some(Intent::Recover(record, journal)) => self.start_recover(&ctx, record, *journal),
            Some(Intent::Maint(action)) => self.start_maintenance(&ctx, action),
            None => {}
        }
    }

    fn blue_availability(&self, ui: &mut egui::Ui, busy: bool, intent: &mut Option<Intent>) {
        let Some(report) = &self.update_report else {
            ui.label("Not checked yet. Press Check for emulator updates.");
            return;
        };
        let Some(inventory) = &self.inventory else {
            return;
        };
        if report.results.is_empty() {
            ui.label("No installed emulator was found to check.");
        }
        let shown: Vec<UpdateResult> = report
            .results
            .iter()
            .filter(|r| !crate::gui_v2::setup_target::hides(ui.ctx(), r.emulator.label()))
            .cloned()
            .collect();
        if shown.is_empty() && !report.results.is_empty() {
            ui.label("The last check found nothing to compare for this emulator.");
        }
        ui.strong(check_summary(&shown));
        for result in &shown {
            let installation = inventory
                .installations
                .iter()
                .find(|i| i.executable_path == result.executable_path);
            // The same row the Update Centre uses: install method in words,
            // and the plain reason when EmuWiz cannot update it itself.
            let row = self
                .blue
                .rows
                .iter()
                .find(|r| r.result.executable_path == result.executable_path)
                .cloned();
            ui.push_id(("blue_update", &result.executable_path), |ui| {
                ui.group(|ui| {
                    // Every row the full width of the page, so rows line up
                    // and a long note wraps inside its row instead of running
                    // across the page.
                    ui.set_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        ui.strong(result.emulator.label());
                        if installation.is_some_and(|i| i.preferred == Some(true)) {
                            ui.colored_label(egui::Color32::from_rgb(110, 190, 120), "Your preferred install");
                        }
                        ui.colored_label(
                            status_colour(result.status),
                            if r_unknown(result) {
                                "Differs from the newest release"
                            } else {
                                update_status_label(result.status)
                            },
                        );
                    });
                    if let Some(row) = &row {
                        // Two installs of one emulator stay clearly apart. On
                        // its own line, because it can hold a long folder.
                        ui.label(row.install_label.as_str());
                    }
                    ui.label(versions_sentence(result));
                    if result.status == UpdateStatus::Offline
                        && let Some(why) = &result.warning
                    {
                        // Said at first glance, so "limit reached, try again in
                        // N minutes" is never hidden behind Advanced Details.
                        ui.label(why.as_str());
                    }
                    if let Some(words) = checked_words(result.checked_unix_seconds, now_seconds()) {
                        ui.small(words);
                    }
                    // Where the file is and why a check was uncertain are
                    // for troubleshooting, not for the first glance.
                    egui::CollapsingHeader::new("Advanced Details")
                        .id_salt(("blue_update_details", &result.executable_path))
                        .show(ui, |ui| {
                            ui.small(format!("Program: {}", result.executable_path.display()));
                            if let Some(warning) = &result.warning {
                                ui.small(warning);
                            }
                            if let Some(manual) = row.as_ref().and_then(|r| r.manual.as_ref()) {
                                ui.small(format!(
                                    "Official download: {} ({}, {}).",
                                    manual.url, manual.package_name, manual.arch
                                ));
                            }
                        });
                    if result.status == UpdateStatus::UpdateAvailable {
                        self.maintenance_actions(ui, busy, result, intent);
                    }
                    if result.status == UpdateStatus::UpdateAvailable
                        && let (Some(installation), Some(row)) = (installation, &row)
                    {
                        match &row.auto_unavailable_reason {
                            None => {
                                if ui
                                    .add_enabled(!busy, egui::Button::new(if r_unknown(result) {
                                        "Replace with the newest release…"
                                    } else {
                                        "Review update"
                                    }))
                                    .on_hover_text(
                                        "Shows exactly what will change. Nothing changes until you confirm.",
                                    )
                                    .clicked()
                                {
                                    *intent = Some(Intent::Review(Box::new((
                                        installation.clone(),
                                        result.clone(),
                                    ))));
                                }
                            }
                            Some(reason) => {
                                ui.small(reason);
                            }
                        }
                    }
                });
            });
        }
    }

    /// The review opens as its own window in the middle of the screen, so it
    /// is where the player is looking, whatever the page's scroll position.
    fn blue_review(&mut self, ui: &mut egui::Ui, busy: bool, intent: &mut Option<Intent>) {
        let Some(review) = self.review.clone() else {
            self.blue.confirm_update = false;
            return;
        };
        let ctx = ui.ctx().clone();
        let mut open = true;
        let height = (ctx.screen_rect().height() - 120.0).clamp(240.0, 560.0);
        crate::ui::components::centered_window(format!(
            "Update {}",
            review.installation.emulator.label()
        ))
        .id(egui::Id::new("blue_update_review_window"))
        .resizable(false)
        .open(&mut open)
        .fixed_size(egui::vec2(560.0, height))
        .show(&ctx, |ui| {
            // The buttons stay in view at any window size; only the facts scroll.
            egui::TopBottomPanel::bottom("blue_update_review_actions")
                .show_separator_line(true)
                .show_inside(ui, |ui| {
                    ui.add_space(4.0);
                    self.blue_review_actions(ui, busy, intent);
                    ui.add_space(4.0);
                });
            egui::CentralPanel::default().show_inside(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    self.blue_review_body(ui);
                });
            });
        });
        // The close box or Escape closes it, never while an update runs; with
        // the question showing, Escape only withdraws the question.
        let escape = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        if escape && self.blue.confirm_update {
            self.blue.confirm_update = false;
        } else if (!open || escape) && !busy && intent.is_none() {
            *intent = Some(Intent::CloseReview);
        }
        if self.blue.confirm_update && self.review.is_some() {
            let name = review.installation.emulator.label();
            egui::Window::new("Are you sure?")
                .id(egui::Id::new("blue_update_confirm_window"))
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
                .show(&ctx, |ui| {
                    ui.label(format!(
                        "Replace {name} {} with {}? The old program is kept and Undo puts it back.",
                        review.plan.installed_version, review.plan.new_version
                    ));
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(!busy, egui::Button::new("Yes, update"))
                            .clicked()
                        {
                            self.blue.confirm_update = false;
                            // The underlying check in start_apply is kept.
                            self.confirmation =
                                update_confirmation_phrase(review.installation.emulator);
                            *intent = Some(Intent::Apply);
                        }
                        if ui.button("Cancel").clicked() {
                            self.blue.confirm_update = false;
                        }
                    });
                });
        }
    }

    /// What an update or Undo ended with, where the player is looking: the
    /// page's own lines sit far up a long page.
    fn blue_result_window(&mut self, ui: &mut egui::Ui) {
        if self.review.is_some() || self.blue.job.is_some() {
            return;
        }
        let (words, good) = match (&self.error, &self.feedback) {
            (Some(e), _) => (e.clone(), false),
            (None, Some(f)) => (f.clone(), true),
            _ => return,
        };
        if self.blue.result_seen.as_deref() == Some(words.as_str()) {
            return;
        }
        let ctx = ui.ctx().clone();
        let mut dismissed = false;
        crate::ui::components::centered_window(if good {
            "Done"
        } else {
            "The update did not finish"
        })
        .id(egui::Id::new("blue_update_result_window"))
        .resizable(false)
        .fixed_size(egui::vec2(480.0, 0.0))
        .show(&ctx, |ui| {
            ui.label(&words);
            if ui.button("OK").clicked() {
                dismissed = true;
            }
        });
        if dismissed || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.blue.result_seen = Some(words);
        }
    }

    fn blue_review_body(&mut self, ui: &mut egui::Ui) {
        let Some(review) = self.review.clone() else {
            return;
        };
        let plan = &review.plan;
        ui.label("Nothing changes while you review.");
        for (label, value) in [
            ("Installed version", plan.installed_version.clone()),
            ("New version", plan.new_version.clone()),
            ("Download", download_size_words(plan.artifact.size)),
            ("Installed at", plan.target_path.display().to_string()),
            (
                "How it is installed",
                installation_type_label(plan.installation_type).to_string(),
            ),
            (
                "Going back",
                format!(
                    "the old program is kept at {}",
                    plan.rollback_path.display()
                ),
            ),
        ] {
            ui.horizontal_wrapped(|ui| {
                ui.strong(format!("{label}:"));
                ui.label(value);
            });
        }
        egui::CollapsingHeader::new("Advanced Details")
            .id_salt("blue_review_advanced")
            .show(ui, |ui| {
                for (label, value) in [
                    ("Channel", channel_label(plan.new_channel).to_string()),
                    ("Official download", plan.artifact.provenance.clone()),
                    (
                        "Published SHA-256",
                        plan.artifact
                            .sha256
                            .clone()
                            .unwrap_or_else(|| "Unavailable".into()),
                    ),
                    (
                        "Safety checks",
                        eligibility_label(plan.eligibility).to_string(),
                    ),
                ] {
                    ui.horizontal_wrapped(|ui| {
                        ui.small(format!("{label}: {value}"));
                    });
                }
            });
        {
            if self
                .blue
                .review_notes
                .as_ref()
                .is_none_or(|(id, _, _)| *id != plan.transaction_id)
            {
                let size = std::fs::metadata(&plan.target_path)
                    .map(|m| format!("{:.1} MiB", m.len() as f64 / 1_048_576.0))
                    .unwrap_or_else(|_| "size unknown".into());
                let why =
                    archivefs_core::emulator_update_centre::update_blocker(&review.installation);
                self.blue.review_notes = Some((plan.transaction_id.clone(), size, why));
            }
            let (_, size, why) = self.blue.review_notes.clone().unwrap_or_default();
            ui.strong(format!(
                "{} {} to {}: the old program is kept ({size}) at {}.",
                review.installation.emulator.label(),
                plan.installed_version,
                plan.new_version,
                plan.rollback_path.display()
            ));
            ui.label(format!(
                "The new program goes to {}; the old one is not deleted, and Undo puts it back.",
                plan.target_path.display()
            ));
            let name = review
                .installation
                .executable_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if !plan.installed_version.is_empty() && name.contains(&plan.installed_version) {
                ui.label(format!(
                    "The name {name} stays, though it now starts {}: shortcuts and your chosen emulator keep working, and this page shows the real version.",
                    plan.new_version
                ));
            }
            if let Some(why) = why {
                ui.label(why);
            }
            if let Some(sentence) = &review.update.warning {
                ui.colored_label(egui::Color32::from_rgb(235, 178, 76), sentence);
            }
        }
        if plan.save_state_warning {
            ui.colored_label(
                egui::Color32::from_rgb(235, 178, 76),
                "Save states made by the old version may not load in the new one. Your save files are not touched.",
            );
        }
        if let Some(warning) = &plan.warning {
            ui.label(warning);
        }
    }

    fn blue_review_actions(&mut self, ui: &mut egui::Ui, busy: bool, intent: &mut Option<Intent>) {
        let Some(review) = self.review.clone() else {
            return;
        };
        let plan = &review.plan;
        if busy {
            let phase = self
                .blue
                .job
                .as_ref()
                .and_then(|job| job.phase.lock().ok().map(|p| *p))
                .unwrap_or("Working…");
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(phase);
            });
            let got = self
                .blue
                .watch
                .received
                .load(std::sync::atomic::Ordering::Relaxed);
            let all = self
                .blue
                .watch
                .total
                .load(std::sync::atomic::Ordering::Relaxed);
            if got > 0 {
                let mib = |n: u64| format!("{:.1} MB", n as f64 / 1_048_576.0);
                if all > 0 {
                    ui.add(
                        egui::ProgressBar::new((got as f32 / all as f32).clamp(0.0, 1.0))
                            .text(format!("{} of {}", mib(got), mib(all))),
                    );
                } else {
                    ui.label(format!("{} downloaded", mib(got)));
                }
            }
            let cancelling = self
                .blue
                .watch
                .cancel
                .load(std::sync::atomic::Ordering::Relaxed);
            if cancelling {
                ui.label("Cancelling… this can take up to half a minute if the connection has gone quiet. The old version stays installed.");
            } else if ui
                .button("Cancel")
                .on_hover_text(
                    "Stops the download. The old version stays installed and keeps working.",
                )
                .clicked()
            {
                self.blue
                    .watch
                    .cancel
                    .store(true, std::sync::atomic::Ordering::Relaxed);
            }
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(150));
            return;
        }
        if plan.eligibility == UpdateExecutionEligibility::Ready {
            ui.label("What will happen: the file is downloaded and checked against its published checksum; the emulator is checked again to be stopped; the current program is moved aside and kept; the new program takes its place. If anything looks wrong, nothing is replaced.");
            if ui
                .add_enabled(!busy, egui::Button::new("Update now"))
                .clicked()
            {
                self.blue.confirm_update = true;
            }
        } else {
            ui.colored_label(
                egui::Color32::from_rgb(235, 178, 76),
                "This update cannot be applied safely right now. EmuWiz will not work around that; nothing was changed.",
            );
        }
        if ui.add_enabled(!busy, egui::Button::new("Close")).clicked() {
            *intent = Some(Intent::CloseReview);
        }
    }

    fn blue_undo(&mut self, ui: &mut egui::Ui, busy: bool, intent: &mut Option<Intent>) {
        if self.records_checking() {
            return;
        }
        let mut targets: Vec<PathBuf> = self
            .records
            .iter()
            .filter_map(|e| e.journal.as_ref().ok())
            .map(|j| j.target_path.clone())
            .collect();
        targets.sort();
        targets.dedup();
        let mut heading = false;
        for target in targets {
            if !self.undo_targets.contains(&target) {
                continue;
            }
            // One emulator's own page offers its own Undo only. Unfinished
            // updates below are shown for every emulator, wherever it is open.
            if self
                .records
                .iter()
                .filter_map(|e| e.journal.as_ref().ok())
                .filter(|j| j.target_path == target)
                .all(|j| crate::gui_v2::setup_target::hides(ui.ctx(), j.emulator.label()))
            {
                continue;
            }
            if !heading {
                ui.separator();
                ui.heading("Undo an update");
                heading = true;
            }
            ui.label(target.display().to_string());
            ui.push_id(&target, |ui| {
                if ui
                    .add_enabled(!busy, egui::Button::new("Review Undo"))
                    .clicked()
                {
                    *intent = Some(Intent::ReviewUndo(target.clone()));
                }
            });
        }
        if let Some(journal) = self.review_journal.clone() {
            let review = ui.group(|ui| {
                ui.strong(format!("Undo {} update", journal.emulator.label()));
                let earlier = if journal.old_version == archivefs_core::emulator_update::UNKNOWN_VERSION {
                    "the earlier".to_string()
                } else {
                    journal.old_version.clone()
                };
                ui.label(format!(
                    "Restores {} {} at {}. Undo re-checks the installed program and the kept copy by hash and refuses if either changed. The newer program is kept beside it, not deleted.",
                    journal.emulator.label(),
                    earlier,
                    journal.target_path.display()
                ));
                let expected = rollback_confirmation_phrase(journal.emulator);
                if self.blue.confirm_undo {
                    ui.strong("Put the earlier program back now?");
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(!busy, egui::Button::new("Yes, undo the update"))
                            .clicked()
                        {
                            self.blue.confirm_undo = false;
                            self.rollback_confirmation = expected.clone();
                            *intent = Some(Intent::Undo);
                        }
                        if ui.button("Cancel").clicked() {
                            self.blue.confirm_undo = false;
                        }
                    });
                } else if ui
                    .add_enabled(!busy, egui::Button::new("Undo update"))
                    .clicked()
                {
                    self.blue.confirm_undo = true;
                }
            });
            // It opens below the list, often out of view: brought into view
            // once, so the button never seems to do nothing.
            if ui
                .data_mut(|data| data.remove_temp::<bool>(undo_review_opened()))
                .is_some()
            {
                review.response.scroll_to_me(Some(egui::Align::Center));
            }
        }
    }

    fn blue_recovery(&self, ui: &mut egui::Ui, busy: bool, intent: &mut Option<Intent>) {
        if self.records_checking() {
            ui.separator();
            ui.label(if self.inventory.is_none() {
                "Looking for your emulators…"
            } else {
                "Checking earlier updates…"
            });
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
            return;
        }
        for (folder, why) in &self.blue.silent_folders {
            ui.separator();
            let words = match why {
                super::Held::NoAnswer => "does not answer",
                super::Held::CannotRead => "cannot be read",
            };
            ui.label(format!(
                "The folder {} {words}, so earlier updates there could not be checked. Emulators in it cannot be updated until that is put right.",
                folder.display()
            ));
        }
        if self.blue.records_failed {
            ui.horizontal_wrapped(|ui| {
                ui.label("Reading the earlier updates stopped twice.");
                if ui.button("Try again").clicked() {
                    *intent = Some(Intent::ReadAgain);
                }
            });
        }
        let attention: Vec<_> = self
            .records
            .iter()
            .zip(self.attention.iter())
            .filter(|(_, needs)| **needs)
            .map(|(entry, _)| entry)
            .collect();
        if attention.is_empty() {
            return;
        }
        ui.separator();
        ui.heading("Recovery required");
        ui.label("An earlier update or Undo did not finish. Recovery only acts when file hashes prove the outcome; otherwise it changes nothing and says why. No program is deleted.");
        for entry in attention {
            match &entry.journal {
                Ok(journal) => {
                    ui.label(format!(
                        "{} {} to {}: {:?} — {}",
                        journal.emulator.label(),
                        journal.old_version,
                        journal.new_version,
                        journal.state,
                        journal.target_path.display()
                    ));
                    ui.push_id(&entry.path, |ui| {
                        if ui
                            .add_enabled(!busy, egui::Button::new("Recover"))
                            .clicked()
                        {
                            *intent = Some(Intent::Recover(
                                entry.path.clone(),
                                Box::new(journal.clone()),
                            ));
                        }
                    });
                }
                Err(problem) => {
                    ui.colored_label(
                        egui::Color32::from_rgb(235, 120, 100),
                        format!(
                            "Record needs manual review at {}: {problem}. Undo and recovery are refused; nothing was changed.",
                            entry.path.display()
                        ),
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;

/// Set by "Review Undo" until the review it opened has been drawn once.
fn undo_review_opened() -> egui::Id {
    egui::Id::new("emulator_undo_review_opened")
}

/// The one sentence above the results. "Up to date" is said only when every
/// emulator was really checked: one that could not be checked is counted and
/// its reason named, never folded into "up to date".
fn check_summary(results: &[UpdateResult]) -> String {
    if results.is_empty() {
        // "No installed emulator was found to check." says it already.
        return String::new();
    }
    let updates = results
        .iter()
        .filter(|r| r.status == UpdateStatus::UpdateAvailable && r.installed_version.is_some())
        .count();
    let mut reasons: Vec<String> = Vec::new();
    let mut unchecked = 0;
    for result in results {
        let reason = match result.status {
            UpdateStatus::Offline
                if result.warning.as_deref().is_some_and(|w| {
                    w.starts_with(archivefs_core::release_feed::RATE_LIMITED_PREFIX)
                }) =>
            {
                "GitHub's free hourly limit was reached; try again in a few minutes, nothing is wrong with your connection"
            }
            UpdateStatus::Offline => "no internet connection",
            UpdateStatus::LatestUnknown => "no release information could be read",
            UpdateStatus::VersionUnknown => "the installed version could not be read",
            UpdateStatus::UpdateAvailable if r_unknown(result) => {
                "the installed version could not be read"
            }
            UpdateStatus::ComparisonUnsupported | UpdateStatus::ChannelMismatch => {
                "its version cannot be compared with the release"
            }
            _ => continue,
        };
        unchecked += 1;
        if !reasons.iter().any(|known| known == reason) {
            reasons.push(reason.to_string());
        }
    }
    let mut parts = Vec::new();
    match updates {
        0 => {}
        1 => parts.push("1 emulator has an update.".to_string()),
        n => parts.push(format!("{n} emulators have updates.")),
    }
    if unchecked > 0 {
        parts.push(format!(
            "{unchecked} could not be checked: {}.",
            reasons.join("; ")
        ));
    }
    if parts.is_empty() {
        "Everything checked is up to date.".to_string()
    } else {
        parts.join(" ")
    }
}

/// A "newer release" claim with no known installed version is not a confirmed
/// update: the file only differs from the newest official release.
/// Which version is installed and which is newest. The newest official file may
/// call itself something else (Cemu 2.6 says 2.0): then both numbers together
/// would look like an update that is missing.
fn versions_sentence(result: &UpdateResult) -> String {
    let plain = |v: &str| v.trim().trim_start_matches('v').to_owned();
    match (&result.installed_version, &result.available_version) {
        (Some(own), Some(newest))
            if result.status == UpdateStatus::UpToDate && plain(own) != plain(newest) =>
        {
            format!(
                "This is the newest official release, {newest}. The program only calls itself {own}."
            )
        }
        (None, Some(newest)) if result.status == UpdateStatus::UpToDate => format!(
            "This file is exactly the newest official release, {newest} (its checksum matches the published one). The program does not report a version of its own."
        ),
        (own, newest) => format!(
            "You have {}; newest is {}",
            own.as_deref().unwrap_or("a version EmuWiz cannot read"),
            newest.as_deref().unwrap_or("not known yet")
        ),
    }
}

fn now_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// When the release information shown was last read from the project, in
/// words. It may be older than this press of the button: answers are kept.
fn checked_words(checked: u64, now: u64) -> Option<String> {
    if checked == 0 || checked > now {
        return None;
    }
    let minutes = (now - checked) / 60;
    Some(match minutes {
        0 => "Release information read just now.".to_string(),
        1 => "Release information read 1 minute ago.".to_string(),
        2..=119 => format!("Release information read {minutes} minutes ago."),
        _ => format!("Release information read {} hours ago.", minutes / 60),
    })
}

fn download_size_words(size: Option<u64>) -> String {
    size.filter(|bytes| *bytes > 0).map_or_else(
        || "size not stated by the publisher".into(),
        |bytes| format!("{:.1} MB", bytes as f64 / 1_000_000.0),
    )
}

fn r_unknown(result: &UpdateResult) -> bool {
    result.status == UpdateStatus::UpdateAvailable && result.installed_version.is_none()
}

fn status_colour(status: UpdateStatus) -> egui::Color32 {
    match status {
        UpdateStatus::UpToDate | UpdateStatus::InstalledNewer => {
            egui::Color32::from_rgb(110, 190, 120)
        }
        UpdateStatus::UpdateAvailable => egui::Color32::from_rgb(235, 178, 76),
        _ => egui::Color32::GRAY,
    }
}
