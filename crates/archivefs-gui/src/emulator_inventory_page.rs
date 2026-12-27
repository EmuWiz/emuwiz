//! Installed-emulator inventory with explicitly reviewed updates and Undo.
//! Saved records support conservative restart recovery for each installation.

use archivefs_core::emulator_download::{
    EmulatorDownloadOptions, HttpsEmulatorDownloadTransport, emulator_download_spec,
    resolve_download_plan,
};
use archivefs_core::emulator_inventory::{
    self, EmulatorInstallation, EmulatorInventory, InstallationType, InventoryEmulator,
};
#[cfg(test)]
use archivefs_core::emulator_update::actionable_undo;
use archivefs_core::emulator_update::{
    self, HttpsUpdateDownloader, OfficialMetadataProvider, QuiescenceEvidence, UpdateArtifact,
    UpdateExecutionEligibility, UpdateExecutionError, UpdateExecutionPlan, UpdateJournal,
    UpdateRecordEntry, UpdateReport, UpdateResult, UpdateStatus, assessed_undo,
    discover_update_records, execute_staged_update, plan_staged_update,
    probe_executable_quiescence, probe_update_quiescence, recover_update,
    remembered_installation_roots, rollback_staged_update,
};
use archivefs_core::managed_emulator_install::{
    ManagedInstallHealth, ManagedInstallVersionRole, ManagedOwnershipState,
};
use eframe::egui;

mod blue;

#[derive(Default)]
pub(crate) struct EmulatorInventoryPageState {
    pub inventory: Option<EmulatorInventory>,
    pub error: Option<String>,
    pub update_report: Option<UpdateReport>,
    review: Option<UpdateReview>,
    review_journal: Option<UpdateJournal>,
    confirmation: String,
    rollback_confirmation: String,
    feedback: Option<String>,
    tracked_running: bool,
    /// Durable update records found on disk (survive a restart).
    records: Vec<UpdateRecordEntry>,
    /// Worked out ONCE when `records` is read (they hash whole programs): the
    /// targets whose latest update can be undone, and which records need
    /// attention. Never recomputed per frame.
    undo_targets: std::collections::BTreeSet<std::path::PathBuf>,
    attention: Vec<bool>,
    /// Blue's single background operation and its (test-only) backend override.
    blue: blue::BlueUpdateState,
}

/// The source a new read really uses, and whether a search is still owed
/// afterwards. A read that would not search does so when an earlier search
/// has not delivered its list. A handed-in list is only the list already
/// known: it never pays the debt, and the search is started again after that
/// read has answered.
///
/// `may_probe` is false right after a recovery: the search then never runs a
/// program to read a version on the bytes just recovered. (A full search that
/// is already running when it is dropped keeps running in the background and
/// may still probe; that cannot be undone.)
fn source_for(
    source: InventorySource,
    search_out: bool,
    may_probe: bool,
) -> (InventorySource, bool) {
    match source {
        InventorySource::ReadOnly if search_out && !may_probe => {
            (InventorySource::SearchReadOnly, true)
        }
        InventorySource::ReadOnly if search_out => (InventorySource::Discover, true),
        InventorySource::Discover if !may_probe => (InventorySource::SearchReadOnly, true),
        InventorySource::Discover => (InventorySource::Discover, true),
        InventorySource::SearchReadOnly => (InventorySource::SearchReadOnly, true),
        other => (other, search_out),
    }
}

/// Where a records read gets the emulators it looks beside: handed in, or
/// searched for on the worker (the whole search, or the one that runs and
/// probes nothing).
enum InventorySource {
    Given(EmulatorInventory),
    Discover,
    /// The same search without running any program to read a version.
    SearchReadOnly,
    /// Looks beside the emulators for records only; the list is not kept.
    ReadOnly,
}

#[derive(Clone)]
struct UpdateReview {
    installation: EmulatorInstallation,
    update: UpdateResult,
    plan: UpdateExecutionPlan,
}

const UPDATE_CONFIRMATION_PREFIX: &str = "UPDATE ";
const ROLLBACK_CONFIRMATION_PREFIX: &str = "ROLL BACK ";

impl EmulatorInventoryPageState {
    pub(crate) fn refresh(&mut self) {
        let remembered = match discovery_roots() {
            Ok(roots) => roots,
            Err(e) => {
                self.error = Some(format!("Update recovery discovery needs review: {e}"));
                return;
            }
        };
        // The search of the usual places runs on the worker with the read of
        // the records; until it answers the last known list stays.
        self.blue.search_may_probe = true;
        self.review_journal = None;
        self.error = None;
        self.start_records_read(InventorySource::Discover, remembered);
        #[cfg(test)]
        self.wait_for_records();
    }

    /// Reads the records and works out what the page draws from them, on a
    /// worker (it hashes whole programs). Each read has a number; an older
    /// answer never replaces a newer one. Until the answer is in the page says
    /// "Checking earlier updates…" and offers neither Undo nor Recover.
    fn start_records_read(&mut self, source: InventorySource, roots: Vec<std::path::PathBuf>) {
        // Starting a read drops the one still running, and with it a search
        // whose list has not arrived: this one searches as well.
        self.blue.last_roots.clone_from(&roots);
        let (source, search_out) =
            source_for(source, self.blue.search_out, self.blue.search_may_probe);
        self.blue.search_out = search_out;
        self.blue.records_seq += 1;
        self.blue.records_failed = false;
        let number = self.blue.records_seq;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (inventory, discovered) = match source {
                InventorySource::Given(inventory) => (inventory, None),
                InventorySource::Discover => {
                    let found = emulator_inventory::discover_installed_emulators();
                    (found.clone(), Some(found))
                }
                InventorySource::SearchReadOnly => {
                    let found = emulator_inventory::discover_installed_emulators_read_only();
                    (found.clone(), Some(found))
                }
                InventorySource::ReadOnly => (
                    emulator_inventory::discover_installed_emulators_read_only(),
                    None,
                ),
            };
            let folders = record_folders(&inventory, &roots);
            let (records, assessment, silent) = read_folders(
                folders,
                RECORD_FOLDER_DEADLINE,
                std::sync::Arc::new(read_one_folder),
            );
            let _ = tx.send(blue::RecordsRead {
                number,
                records,
                assessment,
                silent,
                inventory: discovered,
            });
        });
        self.blue.records_job = Some(rx);
    }

    /// Takes a finished read, if it is the newest one asked for.
    pub(crate) fn poll_records(&mut self) {
        let Some(rx) = &self.blue.records_job else {
            return;
        };
        match rx.try_recv() {
            Ok(read) => {
                self.blue.records_job = None;
                if read.number == self.blue.records_seq {
                    self.undo_targets = read.assessment.undo_targets;
                    self.attention = read.assessment.attention;
                    self.records = read.records;
                    self.blue.silent_folders = read.silent;
                    // A search that found the installed emulators replaces
                    // the last known list, only when it is the newest.
                    if let Some(found) = read.inventory {
                        self.inventory = Some(found);
                        self.blue.search_out = false;
                        self.confirm_updated_claim();
                    } else if self.blue.search_out {
                        // A read that carried only the known list answered
                        // while a search was owed: the search starts now.
                        let source = if self.blue.search_may_probe {
                            InventorySource::Discover
                        } else {
                            InventorySource::SearchReadOnly
                        };
                        let roots = self.blue.last_roots.clone();
                        self.start_records_read(source, roots);
                    }
                    // The Undo review of an update just finished is taken
                    // from the answer that now includes it.
                    if let Some(target) = self.blue.undo_review_wanted.take() {
                        self.review_journal =
                            assessed_undo(&self.records, &self.undo_targets, &target);
                    }
                }
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.blue.records_job = None;
                // Tried again by itself once; after that only on "Try again".
                if self.blue.records_retries == 0 {
                    self.blue.records_retries = 1;
                    self.blue.records_loaded = false;
                } else {
                    self.blue.records_failed = true;
                }
                self.error = Some("Reading the earlier updates stopped unexpectedly.".into());
            }
        }
    }

    /// Whether the earlier updates are still being read.
    pub(crate) fn records_checking(&self) -> bool {
        self.blue.records_job.is_some()
    }

    /// Tests wait for the read; the page never does.
    #[cfg(test)]
    fn wait_for_records(&mut self) {
        while self.records_checking() {
            self.poll_records();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// Reads the records again beside the list already known. The list is
    /// never replaced and never invented: without one the page keeps saying
    /// it is looking. `probe`: whether a search still owed may run programs
    /// to read versions (not on bytes just recovered).
    fn reread_records(&mut self, roots: Vec<std::path::PathBuf>, probe: bool) {
        if !probe {
            self.blue.search_may_probe = false;
        }
        let source = match self.inventory.clone() {
            Some(list) => InventorySource::Given(list),
            None => InventorySource::ReadOnly,
        };
        self.review_journal = None;
        self.error = None;
        self.start_records_read(source, roots);
        #[cfg(test)]
        self.wait_for_records();
    }

    /// Fresh evidence: EmuWiz's own launch tracking AND a process scan for the
    /// executable.  Anything but a clear "stopped" blocks the operation.
    fn quiescence_for(&self, executable: &std::path::Path) -> QuiescenceEvidence {
        QuiescenceEvidence::from_tracked_flag(self.tracked_running)
            .combine(probe_executable_quiescence(executable))
    }

    pub(crate) fn check_for_updates(&mut self) {
        let Some(inventory) = self.inventory.clone() else {
            self.error = Some("Scan the inventory before checking metadata.".into());
            return;
        };
        self.update_report = Some(emulator_update::check_updates(
            &inventory.installations,
            &mut OfficialMetadataProvider::default(),
        ));
    }

    fn review_update(
        &mut self,
        installation: EmulatorInstallation,
        update: UpdateResult,
        quiescence: QuiescenceEvidence,
    ) {
        let artifact = match update_artifact(&installation, &update) {
            Ok(artifact) => artifact,
            Err(error) => {
                self.error = Some(error);
                self.review = None;
                return;
            }
        };
        let plan = plan_staged_update(&installation, &update, artifact, quiescence);
        self.confirmation.clear();
        self.review = Some(UpdateReview {
            installation,
            update,
            plan,
        });
    }

    fn execute_review(&mut self) {
        let Some(review) = self.review.clone() else {
            return;
        };
        let expected = update_confirmation_phrase(review.installation.emulator);
        if self.confirmation.trim() != expected {
            self.error = Some(format!(
                "Type {expected} exactly to confirm this replacement."
            ));
            return;
        }
        if review.plan.eligibility != UpdateExecutionEligibility::Ready {
            self.error = Some(format!("Update is blocked: {:?}.", review.plan.eligibility));
            return;
        }
        let mut downloader = HttpsUpdateDownloader::default();
        let tracked = self.tracked_running;
        let executable = review.plan.target_path.clone();
        // Re-evaluated at the moment of apply (and again right before the
        // executable moves), not the snapshot taken when the review opened.
        let evidence = move || {
            QuiescenceEvidence::from_tracked_flag(tracked)
                .combine(probe_executable_quiescence(&executable))
        };
        let result = execute_staged_update(
            &review.plan,
            &review.installation,
            &review.update,
            evidence,
            &mut downloader,
        );
        self.finish_apply(&review.installation.installation_root, result);
    }

    /// Shared by Gold (synchronous) and Blue (background worker).
    fn finish_apply(
        &mut self,
        root: &std::path::Path,
        result: Result<UpdateJournal, UpdateExecutionError>,
    ) {
        match result {
            Ok(journal) => {
                // Not "Updated" yet: that is said when the next fresh read of
                // this installation shows the new version.
                self.feedback = Some(format!(
                    "The new {} was put in place; checking the version now installed…",
                    journal.emulator.label()
                ));
                self.blue.installations_changed = true;
                self.blue.updated_claim = Some(blue::UpdatedClaim {
                    target: journal.target_path.clone(),
                    label: journal.emulator.label().to_string(),
                    old_version: journal.old_version.clone(),
                    new_version: journal.new_version.clone(),
                    rollback: journal.rollback_path.clone(),
                });
                self.review = None;
                self.confirmation.clear();
                // A phrase typed for an earlier Undo must not arm the new one.
                self.rollback_confirmation.clear();
                // Asked for before the read starts, so the answer that
                // includes this update is the one it is taken from.
                self.blue.undo_review_wanted = Some(journal.target_path.clone());
                self.refresh();
                self.update_report = None;
            }
            Err(error) => {
                // A failure may have followed a real change on disk: reload the
                // saved evidence and drop every snapshot that could authorise a
                // later action, then report from the fresh state.
                self.reload_after_failed_operation(root);
                self.feedback = None;
                self.error = Some(update_error_message(&error));
            }
        }
    }

    /// An update or Undo changed a program (consumed): the emulator cards
    /// must read the installations again, or they keep the old version.
    pub(crate) fn take_installations_changed(&mut self) -> bool {
        std::mem::take(&mut self.blue.installations_changed)
    }

    /// A fresh read of the installed emulators after a Flatpak or package
    /// action, so the card shows what is installed now. Unlike
    /// [`Self::refresh`] it keeps the message just shown (a failure included)
    /// and the Undo review.
    pub(crate) fn read_installations_again(&mut self) {
        let Ok(remembered) = discovery_roots() else {
            return;
        };
        self.blue.search_may_probe = true;
        self.start_records_read(InventorySource::Discover, remembered);
    }

    /// Says what an update came to from the fresh read made after it: the
    /// version now installed, never the update route's own return value.
    fn confirm_updated_claim(&mut self) {
        let Some(claim) = self.blue.updated_claim.take() else {
            return;
        };
        let now = self
            .inventory
            .as_ref()
            .and_then(|i| {
                i.installations
                    .iter()
                    // The list may hold a link to the program the update changed.
                    .find(|i| {
                        i.executable_path == claim.target
                            || archivefs_core::emulator_update_centre::real_executable(
                                &i.executable_path,
                            ) == claim.target
                    })
            })
            .map(|i| i.version.clone())
            // The list may miss a program in a folder of its own. The record
            // just read says it too: Undo is offered only while the file there
            // is exactly the one this update put in place.
            .or_else(|| {
                assessed_undo(&self.records, &self.undo_targets, &claim.target)
                    .map(|journal| Some(journal.new_version))
            });
        let same =
            |a: &str, b: &str| a.trim().trim_start_matches('v') == b.trim().trim_start_matches('v');
        self.feedback = Some(match now {
            Some(Some(v)) if same(&v, &claim.new_version) => format!(
                "Updated {} from {} to {}. The download matched its published SHA-256, and the previous executable is preserved at {}. Undo is available while the installed file is unchanged.",
                claim.label,
                claim.old_version,
                v,
                claim.rollback.display()
            ),
            Some(Some(v)) => format!(
                "The new {} was put in place, but it now reads as version {v}, not {}. Your previous file is kept at {}; use Undo if something is wrong.",
                claim.label,
                claim.new_version,
                claim.rollback.display()
            ),
            Some(None) => format!(
                "The new {} was put in place, but EmuWiz cannot tell which version it is now. Your previous file is kept at {}; use Undo if something is wrong.",
                claim.label,
                claim.rollback.display()
            ),
            None => format!(
                "The new {} was put in place, but it was not found in the list again. Your previous file is kept at {}.",
                claim.label,
                claim.rollback.display()
            ),
        });
    }

    /// After any failed Apply/Undo: re-read the durable records for the affected
    /// installation, and discard the review, the Undo snapshot and both typed
    /// confirmations so nothing stale can authorise a different action.
    fn reload_after_failed_operation(&mut self, root: &std::path::Path) {
        let mut roots: Vec<std::path::PathBuf> = self
            .records
            .iter()
            .filter_map(|e| {
                e.path
                    .parent()
                    .and_then(std::path::Path::parent)
                    .map(std::path::Path::to_path_buf)
            })
            .collect();
        roots.push(root.to_path_buf());
        roots.sort();
        roots.dedup();
        self.reread_records(roots, true);
        self.review = None;
        self.review_journal = None;
        self.confirmation.clear();
        self.rollback_confirmation.clear();
    }

    fn rollback_review(&mut self) {
        let Some(journal) = self.review_journal.clone() else {
            return;
        };
        let tracked = self.tracked_running;
        let probed_record = journal.clone();
        let evidence = move || {
            QuiescenceEvidence::from_tracked_flag(tracked)
                .combine(emulator_update::probe_update_quiescence(&probed_record))
        };
        self.rollback_review_with(evidence);
    }

    fn rollback_review_with(&mut self, evidence: impl FnMut() -> QuiescenceEvidence) {
        let Some(journal) = self.review_journal.clone() else {
            return;
        };
        let expected = rollback_confirmation_phrase(journal.emulator);
        if self.rollback_confirmation.trim() != expected {
            self.error = Some(format!("Type {expected} exactly to confirm rollback."));
            return;
        }
        let result = rollback_staged_update(&journal, evidence);
        self.finish_rollback(&journal, result);
    }

    fn finish_rollback(
        &mut self,
        journal: &UpdateJournal,
        result: Result<UpdateJournal, UpdateExecutionError>,
    ) {
        match result {
            Ok(restored) => {
                let kept = restored
                    .displaced_path
                    .as_ref()
                    .map(|path| format!(" The replaced executable was kept at {}.", path.display()))
                    .unwrap_or_default();
                self.feedback = Some(format!(
                    "Restored {} {}: the file now at the install path matches the recorded original SHA-256.{kept}",
                    restored.emulator.label(),
                    restored.old_version
                ));
                self.review_journal = None;
                self.rollback_confirmation.clear();
                self.blue.installations_changed = true;
                self.refresh();
                self.update_report = None;
            }
            Err(error) => {
                let root = journal
                    .target_path
                    .parent()
                    .map(std::path::Path::to_path_buf)
                    .unwrap_or_default();
                self.reload_after_failed_operation(&root);
                self.feedback = None;
                self.error = Some(update_error_message(&error));
            }
        }
    }

    pub(crate) fn show(&mut self, ui: &mut egui::Ui, emulator_running: bool) {
        self.tracked_running = emulator_running;
        ui.heading("Emulator Manager");
        ui.label("Review installed emulators and saved update records. Changes require explicit confirmation.");
        if ui.button("Refresh inventory").clicked() {
            self.refresh();
        }
        if ui.button("Check for Updates").clicked() {
            self.check_for_updates();
        }
        if let Some(error) = &self.error {
            ui.colored_label(egui::Color32::from_rgb(180, 70, 55), error);
        }
        if let Some(feedback) = &self.feedback {
            ui.label(feedback);
        }
        let Some(inventory) = self.inventory.clone() else {
            ui.label("Inventory has not been scanned yet.");
            return;
        };
        if inventory.installations.is_empty() && inventory.managed_installations.is_empty() {
            ui.label("No installed executable was detected. Saved update records remain available for review.");
            self.show_recovery(ui);
            self.show_undo_choices(ui);
            self.show_update_review(ui);
            return;
        }
        egui::Grid::new("emulator_inventory_grid")
            .striped(true)
            .show(ui, |ui| {
                for heading in [
                    "Emulator",
                    "Version",
                    "Channel",
                    "Install type",
                    "Install root",
                    "Executable",
                    "Update method",
                    "EmuWiz use",
                    "Warnings",
                    "Update status",
                    "Action",
                ] {
                    ui.strong(heading);
                }
                ui.end_row();
                let installations = inventory.installations.clone();
                for install in &installations {
                    let update =
                        self.update_report
                            .as_ref()
                            .and_then(|report| {
                                report.results.iter().find(|result| {
                                    result.executable_path == install.executable_path
                                })
                            })
                            .cloned();
                    ui.label(install.emulator.label());
                    ui.label(install.version.as_deref().unwrap_or("Unknown"));
                    ui.label(channel_label(install.channel));
                    ui.label(installation_type_label(install.installation_type));
                    ui.label(install.installation_root.display().to_string());
                    ui.label(install.executable_path.display().to_string());
                    ui.label(update_label(install.update_capability));
                    ui.label(match install.preferred {
                        Some(true) => "Currently used by EmuWiz",
                        Some(false) => "Not preferred",
                        None => "Preferred installation not established",
                    });
                    ui.label(install.warnings.len().to_string());
                    if let Some(update) = update {
                        ui.label(update_status_label(update.status));
                        if update.status == UpdateStatus::UpdateAvailable
                            && ui.button("Review Update").clicked()
                        {
                            let evidence = self.quiescence_for(&install.executable_path);
                            self.review_update(install.clone(), update, evidence);
                        } else if update.status != UpdateStatus::UpdateAvailable {
                            ui.label("—");
                        }
                    } else {
                        ui.label("Not checked");
                        ui.label("—");
                    }
                    ui.end_row();
                }
            });
        if !inventory.managed_installations.is_empty() {
            ui.separator();
            ui.heading("EmuWiz-managed installations");
            ui.label("Managed versions are shown separately from external installs. No adoption or update controls are available here.");
            egui::Grid::new("managed_emulator_inventory_grid")
                .striped(true)
                .show(ui, |ui| {
                    for heading in [
                        "Emulator",
                        "Version",
                        "Channel",
                        "Status",
                        "Install root",
                        "Health",
                        "Provenance",
                    ] {
                        ui.strong(heading);
                    }
                    ui.end_row();
                    for managed in &inventory.managed_installations {
                        ui.label(&managed.emulator_id);
                        ui.label(managed.installed_version.as_deref().unwrap_or("Unknown"));
                        ui.label(managed.channel.map(channel_label).unwrap_or("Unknown"));
                        ui.label(managed_role_label(managed.role));
                        ui.label(managed.install_root.display().to_string());
                        ui.label(managed_health_label(managed.health));
                        ui.label(match managed.ownership {
                            ManagedOwnershipState::Managed => "Managed by EmuWiz",
                            ManagedOwnershipState::BrokenManagedState => {
                                "Managed record needs review"
                            }
                            _ => "Unknown ownership",
                        });
                        ui.end_row();
                    }
                });
        }
        let unknown = inventory
            .installations
            .iter()
            .filter(|i| matches!(i.installation_type, InstallationType::Unknown))
            .count();
        if unknown > 0 {
            ui.label(format!("{unknown} installation(s) have an unknown installation type; no assumption was made."));
        }
        ui.separator();
        ui.small("Installation, channel switching, and deletion actions are not available here.");
        if emulator_running {
            ui.label("An EmuWiz-tracked emulator process is active; update execution is blocked.");
        }
        self.show_undo_choices(ui);
        self.show_update_review(ui);
        self.show_recovery(ui);
    }

    fn review_undo_for(&mut self, target: &std::path::Path) {
        self.review_journal = assessed_undo(&self.records, &self.undo_targets, target);
        self.rollback_confirmation.clear();
    }

    fn show_undo_choices(&mut self, ui: &mut egui::Ui) {
        let mut targets: Vec<_> = self
            .records
            .iter()
            .filter_map(|e| e.journal.as_ref().ok())
            .map(|j| j.target_path.clone())
            .collect();
        targets.sort();
        targets.dedup();
        for target in targets {
            if self.undo_targets.contains(&target) {
                ui.horizontal(|ui| {
                    ui.label(format!("Undo for {}", target.display()));
                    if ui.button("Review Undo").clicked() {
                        self.review_undo_for(&target);
                    }
                });
            } else if self.records.iter().any(|e| {
                !e.superseded
                    && e.journal.as_ref().is_ok_and(|j| {
                        j.target_path == target
                            && j.state == emulator_update::UpdateTransactionState::Published
                            && !j.has_ownership_evidence()
                    })
            }) {
                // Offering a control that cannot run would be untruthful.
                ui.label(format!(
                    "Undo unavailable for {}: this update record predates executable ownership receipts, so EmuWiz cannot prove which files are its own. Review it manually.",
                    target.display()
                ));
            }
        }
    }

    fn show_recovery(&mut self, ui: &mut egui::Ui) {
        let attention: Vec<UpdateRecordEntry> = self
            .records
            .iter()
            .zip(self.attention.iter())
            .filter(|(_, needs)| **needs)
            .map(|(entry, _)| entry.clone())
            .collect();
        if attention.is_empty() {
            return;
        }
        ui.separator();
        ui.heading("Interrupted or unreadable update records");
        ui.label("An earlier update or undo did not finish cleanly. Recovery only acts when file hashes prove the outcome; otherwise it changes nothing and reports why.");
        for entry in attention {
            match &entry.journal {
                Ok(journal) => {
                    ui.label(format!(
                        "{} {} -> {}: {:?} — {}",
                        journal.emulator.label(),
                        journal.old_version,
                        journal.new_version,
                        journal.state,
                        journal.target_path.display()
                    ));
                    if ui.button("Recover (conservative)").clicked() {
                        let tracked = self.tracked_running;
                        let j = journal.clone();
                        self.recover_record_with(&entry.path, move || {
                            QuiescenceEvidence::from_tracked_flag(tracked)
                                .combine(probe_update_quiescence(&j))
                        });
                    }
                }
                Err(problem) => {
                    ui.colored_label(
                        egui::Color32::from_rgb(180, 70, 55),
                        format!("Record requires review at {}: {problem}. Undo and recovery are refused; nothing was changed.", entry.path.display()),
                    );
                }
            }
        }
    }

    fn recover_record_with(
        &mut self,
        path: &std::path::Path,
        evidence: impl FnMut() -> QuiescenceEvidence,
    ) {
        self.feedback = None;
        self.finish_recover(recover_update(path, evidence));
    }

    fn finish_recover(&mut self, result: Result<UpdateJournal, UpdateExecutionError>) {
        match result {
            Ok(done) => {
                self.error = None;
                self.feedback = Some(
                    if matches!(
                        done.state,
                        emulator_update::UpdateTransactionState::Failed
                            | emulator_update::UpdateTransactionState::RolledBack
                    ) {
                        let version = if done.old_version
                            == archivefs_core::emulator_update::UNKNOWN_VERSION
                        {
                            String::new()
                        } else {
                            format!(" {}", done.old_version)
                        };
                        format!(
                            "{}{version} is unchanged and ready to use. The update did not finish; nothing was lost.",
                            done.emulator.label()
                        )
                    } else {
                        format!(
                            "Recovery finished for {} ({:?}). The files were checked against their recorded checksums.",
                            done.target_path.display(),
                            done.state
                        )
                    },
                );
                // Refresh only saved evidence here; discovery must not execute
                // version probes on bytes that were just recovered.
                let roots = self
                    .records
                    .iter()
                    .filter_map(|e| {
                        e.path
                            .parent()
                            .and_then(std::path::Path::parent)
                            .map(std::path::Path::to_path_buf)
                    })
                    .collect();
                self.reread_records(roots, false);
            }
            Err(e) => self.error = Some(update_error_message(&e)),
        }
    }

    fn show_update_review(&mut self, ui: &mut egui::Ui) {
        let Some(review) = self.review.as_ref() else {
            if self.review_journal.is_some() {
                self.show_rollback_review(ui);
            }
            return;
        };
        ui.separator();
        ui.heading("Update review");
        ui.label("Nothing is changed until the exact confirmation phrase is entered.");
        detail_row(ui, "Emulator", review.installation.emulator.label());
        detail_row(ui, "Current version", &review.plan.installed_version);
        detail_row(ui, "Available version", &review.plan.new_version);
        detail_row(ui, "Channel", channel_label(review.plan.new_channel));
        detail_row(
            ui,
            "Install type",
            installation_type_label(review.plan.installation_type),
        );
        detail_row(
            ui,
            "Executable",
            &review.plan.target_path.display().to_string(),
        );
        detail_row(ui, "Artifact source", &review.plan.artifact.provenance);
        detail_row(
            ui,
            "Checksum",
            review
                .plan
                .artifact
                .sha256
                .as_deref()
                .unwrap_or("Unavailable"),
        );
        detail_row(
            ui,
            "Eligibility",
            eligibility_label(review.plan.eligibility),
        );
        if review.plan.save_state_warning {
            ui.label("Warning: updating may affect compatibility with existing save states.");
        }
        if let Some(warning) = &review.plan.warning {
            ui.label(warning);
        }
        if review.plan.eligibility == UpdateExecutionEligibility::Ready {
            let expected = update_confirmation_phrase(review.installation.emulator);
            ui.label(format!("Type {expected} to confirm."));
            ui.text_edit_singleline(&mut self.confirmation);
            if ui.button("Confirm update").clicked() {
                self.execute_review();
            }
        } else {
            ui.label("This update cannot be executed safely from this installation.");
        }
        if ui.button("Close review").clicked() {
            self.review = None;
            self.confirmation.clear();
        }
    }

    fn show_rollback_review(&mut self, ui: &mut egui::Ui) {
        let Some(journal) = self.review_journal.as_ref() else {
            return;
        };
        ui.separator();
        ui.heading("Rollback available");
        detail_row(
            ui,
            "Installation",
            &journal.target_path.display().to_string(),
        );
        ui.label("The previous executable is preserved and recorded by hash. Undo re-checks both the installed file and the preserved copy, and refuses if either changed.");
        let expected = rollback_confirmation_phrase(journal.emulator);
        ui.label(format!("Type {expected} to restore the previous version."));
        ui.text_edit_singleline(&mut self.rollback_confirmation);
        if ui.button("Roll Back Update").clicked() {
            self.rollback_review();
        }
    }
}

fn update_artifact(
    installation: &EmulatorInstallation,
    update: &UpdateResult,
) -> Result<UpdateArtifact, String> {
    if archivefs_core::emulator_download::is_link_only(installation.emulator.label()) {
        return Err(format!(
            "{} is offered from its official page only; EmuWiz does not download it.",
            installation.emulator.label()
        ));
    }
    let id = match installation.emulator {
        InventoryEmulator::Mame => "mame",
        InventoryEmulator::Dolphin => "dolphin",
        InventoryEmulator::Rpcs3 => "rpcs3",
        InventoryEmulator::Pcsx2 => "pcsx2",
        InventoryEmulator::Ppsspp => "ppsspp",
        InventoryEmulator::DuckStation => "duckstation",
        InventoryEmulator::Xemu => "xemu",
        InventoryEmulator::ShadPs4 => "shadps4",
        InventoryEmulator::Flycast => "flycast",
        InventoryEmulator::Stella => "stella",
        InventoryEmulator::Hatari => "hatari",
        InventoryEmulator::FsUae => "fs-uae",
        InventoryEmulator::Azahar => "azahar",
        InventoryEmulator::Vice => "vice",
        InventoryEmulator::Atari800 => "atari800",
        InventoryEmulator::ScummVm => "scummvm",
        InventoryEmulator::DosBox => "dosbox",
        InventoryEmulator::Caprice32 => "caprice32",
        InventoryEmulator::Beebjit => "beebjit",
        InventoryEmulator::Cemu => "cemu",
        InventoryEmulator::Amiberry => "amiberry",
        InventoryEmulator::Mesen => "mesen",
        InventoryEmulator::Mgba => "mgba",
        InventoryEmulator::Vita3k => "vita3k",
        InventoryEmulator::Xenia => "xenia",
        InventoryEmulator::Eden => "eden",
        InventoryEmulator::Rmg => "rmg",
        InventoryEmulator::MelonDs => "melonds",
    };
    let spec = emulator_download_spec(id).ok_or_else(|| {
        "No official artifact resolver is configured for this emulator.".to_string()
    })?;
    let transport = HttpsEmulatorDownloadTransport::default();
    let resolved = resolve_download_plan(
        &installation.installation_root,
        spec,
        &transport,
        &EmulatorDownloadOptions::default(),
    )
    .map_err(|error| {
        // A way forward next to the reason: the project's own release page.
        let page = spec
            .github_api_url
            .and_then(|url| url.strip_prefix("https://api.github.com/repos/"))
            .and_then(|path| path.strip_suffix("/latest"))
            .map(|path| {
                format!(" You can also download it yourself from https://github.com/{path}.")
            })
            .unwrap_or_default();
        format!(
            "The update could not be prepared: {}.{page} Nothing on your computer was changed.",
            error.to_string().trim_end_matches('.')
        )
    })?;
    let Some(version) = update.available_version.clone() else {
        return Err("Available version is unknown; update was not prepared.".into());
    };
    // The same reading of tag and title the row used (`build-<sha>` is its title's version).
    if archivefs_core::emulator_update::release_version(
        &resolved.release_tag,
        resolved.release_name.as_deref(),
    ) != version
        || resolved.expected_sha256.is_none()
    {
        return Err("The reviewed update artifact is stale or lacks a published checksum.".into());
    }
    Ok(UpdateArtifact {
        size: resolved.asset_size,
        version,
        channel: update.available_channel,
        url: resolved.asset_url,
        sha256: resolved.expected_sha256,
        source: update.source,
        provenance: resolved.asset_name,
    })
}

fn update_error_message(error: &UpdateExecutionError) -> String {
    let state = match error {
        UpdateExecutionError::NeedsReconciliation(_) | UpdateExecutionError::Record(_) => {
            "RECOVERY REQUIRED: the operation may be partly applied. Look at \"Recovery required\" on this page: it says what can be done for each earlier update. No executable was deleted."
        }
        _ => "No executable was replaced or removed by this attempt.",
    };
    format!("Emulator update did not complete: {error}. {state}")
}

fn update_confirmation_phrase(emulator: InventoryEmulator) -> String {
    format!(
        "{UPDATE_CONFIRMATION_PREFIX}{}",
        emulator.label().to_ascii_uppercase()
    )
}

fn rollback_confirmation_phrase(emulator: InventoryEmulator) -> String {
    format!(
        "{ROLLBACK_CONFIRMATION_PREFIX}{}",
        emulator.label().to_ascii_uppercase()
    )
}

fn eligibility_label(eligibility: UpdateExecutionEligibility) -> &'static str {
    match eligibility {
        UpdateExecutionEligibility::Ready => "Ready to update",
        UpdateExecutionEligibility::RunningBlocked => "Blocked: emulator is running",
        UpdateExecutionEligibility::QuiescenceUnknown => {
            "Blocked: EmuWiz can't tell whether the emulator is closed (a program it cannot look at could be it)"
        }
        UpdateExecutionEligibility::UnsupportedInstallType => {
            "Blocked: installation type is not managed by EmuWiz"
        }
        UpdateExecutionEligibility::VersionUnknown => "Blocked: installed version is unknown",
        UpdateExecutionEligibility::StaleMetadata => "Blocked: update metadata is stale",
        UpdateExecutionEligibility::InvalidTarget => "Blocked: target is invalid",
        UpdateExecutionEligibility::VerificationUnavailable => {
            "Blocked: checksum verification unavailable"
        }
        UpdateExecutionEligibility::ReviewRequired => "Review required",
    }
}

fn detail_row(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.strong(format!("{label}:"));
        ui.label(value);
    });
}

fn update_status_label(status: UpdateStatus) -> &'static str {
    match status {
        UpdateStatus::UpToDate => "Up to date",
        UpdateStatus::UpdateAvailable => "Update available",
        UpdateStatus::InstalledNewer => "Installed newer",
        UpdateStatus::VersionUnknown => "Installed version unknown",
        UpdateStatus::LatestUnknown => "Latest unknown",
        UpdateStatus::ChannelMismatch => "Channel mismatch",
        UpdateStatus::ComparisonUnsupported => "Comparison unsupported",
        UpdateStatus::Offline => "Offline",
    }
}

fn channel_label(channel: archivefs_core::emulator_inventory::BuildChannel) -> &'static str {
    use archivefs_core::emulator_inventory::BuildChannel::*;
    match channel {
        Stable => "Stable",
        Beta => "Beta",
        Development => "Development",
        Nightly => "Nightly",
        Canary => "Canary",
        Custom => "Custom",
        Unknown => "Unknown",
    }
}

fn installation_type_label(kind: InstallationType) -> &'static str {
    match kind {
        InstallationType::SystemPackage => "System package",
        InstallationType::Flatpak => "Flatpak",
        InstallationType::AppImage => "AppImage",
        InstallationType::Portable => "Portable",
        InstallationType::Manual => "Manual",
        InstallationType::Managed => "Managed",
        InstallationType::Unknown => "Unknown",
    }
}

fn managed_role_label(role: ManagedInstallVersionRole) -> &'static str {
    match role {
        ManagedInstallVersionRole::Current => "Current managed version",
        ManagedInstallVersionRole::Previous => "Previous managed version",
        ManagedInstallVersionRole::Historical => "Historical managed version",
        ManagedInstallVersionRole::BrokenReference => "Broken current reference",
        ManagedInstallVersionRole::Unknown => "Unknown managed status",
    }
}

fn managed_health_label(health: ManagedInstallHealth) -> &'static str {
    match health {
        ManagedInstallHealth::Healthy => "Healthy",
        ManagedInstallHealth::StaleManifest => "Managed install changed",
        ManagedInstallHealth::BrokenManagedState => "Broken managed state",
        ManagedInstallHealth::MissingExecutable => "Executable missing",
        ManagedInstallHealth::HashMismatch => "Executable hash mismatch",
        ManagedInstallHealth::InvalidManifest => "Invalid manifest",
        ManagedInstallHealth::OutsideManagedRoot => "Outside managed root",
    }
}

fn update_label(kind: archivefs_core::emulator_inventory::UpdateCapability) -> &'static str {
    use archivefs_core::emulator_inventory::UpdateCapability::*;
    match kind {
        PackageManager => "Package manager",
        Flatpak => "Flatpak",
        UpstreamRelease => "Upstream release",
        PortableManaged => "Managed portable",
        ManualUnknown => "Unknown / manual",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::emulator_update::UpdateTransactionState;

    #[test]
    fn page_keeps_install_and_channel_mutations_out_of_scope() {
        let labels = [
            "Refresh inventory",
            "Read-only inventory",
            "Installation, channel switching, and deletion actions are not available here.",
        ];
        assert!(
            labels
                .iter()
                .all(|label| !label.contains("Install emulator"))
        );
        assert!(labels.iter().all(|label| !label.contains("Switch channel")));
    }

    #[test]
    fn confirmations_are_exact_and_typed() {
        assert_eq!(
            update_confirmation_phrase(InventoryEmulator::Pcsx2),
            "UPDATE PCSX2"
        );
        assert_eq!(
            rollback_confirmation_phrase(InventoryEmulator::Rpcs3),
            "ROLL BACK RPCS3"
        );
        assert_ne!(
            update_confirmation_phrase(InventoryEmulator::Dolphin),
            "UPDATE dolphin"
        );
    }

    #[test]
    fn unsupported_and_unknown_statuses_are_not_reported_as_current() {
        assert_eq!(
            eligibility_label(UpdateExecutionEligibility::UnsupportedInstallType),
            "Blocked: installation type is not managed by EmuWiz"
        );
        assert_eq!(update_status_label(UpdateStatus::Offline), "Offline");
        assert_ne!(update_status_label(UpdateStatus::Offline), "Up to date");
        assert_eq!(
            update_status_label(UpdateStatus::VersionUnknown),
            "Installed version unknown"
        );
    }
    include!("emulator_inventory_page/recovery_tests.rs");
}

/// Where update records are looked for besides discovered installations:
/// the remembered installation roots and the bounded PATH entries.
fn discovery_roots() -> Result<Vec<std::path::PathBuf>, String> {
    let mut remembered = remembered_installation_roots().map_err(|e| e.to_string())?;
    remembered.extend(std::env::var_os("PATH").into_iter().flat_map(|p| {
        std::env::split_paths(&p)
            .take(emulator_inventory::MAX_PATH_ENTRIES)
            .collect::<Vec<_>>()
    }));
    Ok(remembered)
}

/// How long one remembered folder gets to answer when its records are read.
const RECORD_FOLDER_DEADLINE: std::time::Duration = std::time::Duration::from_secs(45);

/// The folders whose saved update records are looked at.
fn record_folders(
    inventory: &EmulatorInventory,
    remembered: &[std::path::PathBuf],
) -> Vec<std::path::PathBuf> {
    let mut roots: Vec<std::path::PathBuf> = inventory
        .installations
        .iter()
        .map(|i| i.installation_root.clone())
        .chain(
            inventory
                .managed_installations
                .iter()
                .map(|i| i.install_root.clone()),
        )
        .chain(remembered.iter().cloned())
        .collect();
    roots.sort();
    roots.dedup();
    roots
}

/// Why a folder's records were not read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Held {
    /// The storage did not answer in time (or was not asked: earlier
    /// questions of it have not ended).
    NoAnswer,
    /// The storage answered with an error, or the read stopped.
    CannotRead,
}

/// One folder's read.
enum FolderRead {
    Found(
        Vec<UpdateRecordEntry>,
        archivefs_core::emulator_update::RecordAssessment,
    ),
    /// The folder is not there (a deleted one, a PATH entry that does not
    /// exist, a drive that is not mounted): no records, nothing to update.
    Nothing,
    Held(Held),
}

/// One folder's records and what the page draws from them. A folder that does
/// not answer a bounded question is not read at all.
fn read_one_folder(folder: &std::path::Path) -> FolderRead {
    use archivefs_core::source_availability::{Bounded, SourceProber};
    match SourceProber::live().stat_bounded(folder, true) {
        Bounded::Answered(_) => {}
        Bounded::Absent => return FolderRead::Nothing,
        Bounded::Unreadable(_) => return FolderRead::Held(Held::CannotRead),
        Bounded::Stalled | Bounded::BudgetSpent | Bounded::NotStarted => {
            return FolderRead::Held(Held::NoAnswer);
        }
    }
    let records = discover_update_records(folder);
    let assessment = archivefs_core::emulator_update::assess_records(&records);
    FolderRead::Found(records, assessment)
}

type FolderReader = std::sync::Arc<dyn Fn(&std::path::Path) -> FolderRead + Send + Sync>;

/// Reads every folder on a thread of its own, all at once, and gives each the
/// same `deadline`. A folder that does not answer in time (or whose bounded
/// question is refused) is named in `silent` and its records are left out;
/// every other folder is used as usual.
fn read_folders(
    folders: Vec<std::path::PathBuf>,
    deadline: std::time::Duration,
    reader: FolderReader,
) -> (
    Vec<UpdateRecordEntry>,
    archivefs_core::emulator_update::RecordAssessment,
    Vec<(std::path::PathBuf, Held)>,
) {
    let started = std::time::Instant::now();
    let jobs: Vec<_> = folders
        .into_iter()
        .map(|folder| {
            let (tx, rx) = std::sync::mpsc::channel();
            let reader = reader.clone();
            let worker_folder = folder.clone();
            std::thread::spawn(move || {
                let _ = tx.send(reader(&worker_folder));
            });
            (folder, rx)
        })
        .collect();
    let mut records = Vec::new();
    let mut assessment = archivefs_core::emulator_update::RecordAssessment::default();
    let mut silent = Vec::new();
    for (folder, rx) in jobs {
        let left = deadline.saturating_sub(started.elapsed());
        match rx.recv_timeout(left) {
            Ok(FolderRead::Found(found, part)) => {
                records.extend(found);
                assessment.undo_targets.extend(part.undo_targets);
                assessment.attention.extend(part.attention);
            }
            Ok(FolderRead::Nothing) => {}
            Ok(FolderRead::Held(why)) => silent.push((folder, why)),
            // The read stopped (a panic): held back like an unreadable folder.
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                silent.push((folder, Held::CannotRead));
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                silent.push((folder, Held::NoAnswer));
            }
        }
    }
    (records, assessment, silent)
}
