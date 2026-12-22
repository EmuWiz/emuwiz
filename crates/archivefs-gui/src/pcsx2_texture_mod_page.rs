//! PCSX2 texture replacements embedded in Cheats & Mods.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{SystemTime, UNIX_EPOCH};

use archivefs_core::game_identity::GameIdentityReport;
use archivefs_core::patch_manager::{
    Pcsx2Profile, Pcsx2TexturePackApplyResult, Pcsx2TexturePackPlan,
    Pcsx2TexturePackPreviewRequest, SharedApplyConfirmation, SharedApplyEntry, SharedApplyOptions,
    SharedApplyOutcome, SharedApplyResult, SharedApplyStatus, SharedDestinationOutcome,
    SharedEntryDestination, SharedRollbackConfirmation, SharedRollbackOptions,
    SharedRollbackOutcome, SharedRollbackPreview, SharedRollbackResult, SharedTransactionPlan,
    build_pcsx2_texture_pack_preview, build_pcsx2_texture_pack_transaction_plan,
    default_shared_backup_root, default_shared_history_root, execute_pcsx2_texture_pack_apply,
    execute_shared_rollback, generate_shared_operation_id, preview_shared_rollback,
    shared_destination_outcome, shared_entry_destination, shared_rollback_can_reverse,
    verified_pcsx2_texture_identity,
};
use eframe::egui;

use crate::emulator_setup::play_copy::{self, PlayCopy, PlayCopyLookup, SameCopy};
use crate::ui::components as widgets;

/// Which PCSX2 Play uses now. Production: `pcsx2_play_copy_now`.
pub(crate) type FindPlayCopy = fn() -> PlayCopy<Pcsx2Profile>;

/// Play's own lookup; in tests, which have no config isolation, nothing is
/// found unless a test supplies `find_play_copy`.
fn default_find() -> FindPlayCopy {
    if cfg!(test) {
        || PlayCopy::NotFound
    } else {
        play_copy::pcsx2_play_copy_now
    }
}

#[derive(Default)]
pub(crate) struct Pcsx2TextureModPageState {
    key: Option<(PathBuf, String)>,
    stage: Option<Stage>,
    /// Which PCSX2 Play uses, found on a worker.
    play_copy: PlayCopyLookup<Pcsx2Profile>,
    /// The copy the pack was chosen for; the install rechecks it.
    planned_copy: Option<SameCopy>,
    /// Replaces `pcsx2_play_copy_now` (tests never look at the real machine).
    pub(crate) find_play_copy: Option<FindPlayCopy>,
}

enum Stage {
    Picking {
        receiver: Receiver<Option<PathBuf>>,
        archive: PathBuf,
        profile: Pcsx2Profile,
        report: Option<GameIdentityReport>,
    },
    Preview {
        plan: Pcsx2TexturePackPlan,
        transaction: SharedTransactionPlan,
        destination: PathBuf,
    },
    Applying {
        receiver: Receiver<Result<Pcsx2TexturePackApplyResult, String>>,
        destination: PathBuf,
    },
    /// The install worker finished; `result.journal.status` says how, and
    /// `rollback` is the core's automatic rollback (`None`: it did not run).
    Applied {
        result: SharedApplyResult,
        rollback: Option<SharedRollbackResult>,
        warnings: Vec<String>,
        destination: PathBuf,
    },
    RollbackPreview {
        preview: SharedRollbackPreview,
        destination: PathBuf,
        /// The result Undo was opened from, so a refused Undo can go back to it.
        back: Box<Stage>,
    },
    RollingBack(Receiver<Result<SharedRollbackResult, String>>),
    Failed(String),
}

impl Pcsx2TextureModPageState {
    fn sync(&mut self, archive: &Path, profile: &Pcsx2Profile) {
        let key = (archive.to_path_buf(), profile.profile_id.clone());
        if self.key.as_ref() != Some(&key) {
            self.key = Some(key);
            self.stage = None;
        }
    }

    pub(crate) fn is_busy(&self) -> bool {
        matches!(
            self.stage,
            Some(Stage::Picking { .. } | Stage::Applying { .. } | Stage::RollingBack(_))
        )
    }

    pub(crate) fn poll(&mut self) -> bool {
        let Some(stage) = self.stage.take() else {
            return false;
        };
        match stage {
            Stage::Picking {
                receiver,
                archive,
                profile,
                report,
            } => match receiver.try_recv() {
                Ok(Some(path)) => {
                    let result = report
                        .as_ref()
                        .ok_or_else(|| "verified PS2 identity is required before Apply".to_string())
                        .and_then(|report| {
                            verified_pcsx2_texture_identity(&archive, report)
                                .map_err(|e| e.to_string())
                        })
                        .and_then(|identity| {
                            let request = Pcsx2TexturePackPreviewRequest {
                                selected_pack: path.clone(),
                                source_root: path,
                                identity,
                                profile,
                            };
                            build_pcsx2_texture_pack_preview(&request).map_err(|e| e.to_string())
                        });
                    self.stage = match result {
                        Ok(plan) => {
                            let destination = plan
                                .report
                                .entries
                                .first()
                                .map(|e| e.destination_root.clone())
                                .unwrap_or_default();
                            match build_pcsx2_texture_pack_transaction_plan(
                                &plan,
                                self.key
                                    .as_ref()
                                    .map(|(_, id)| id.as_str())
                                    .unwrap_or_default(),
                                &plan.inspection.source_root,
                            ) {
                                Ok(transaction) => Some(Stage::Preview {
                                    plan,
                                    transaction,
                                    destination,
                                }),
                                Err(e) => Some(Stage::Failed(e.detail)),
                            }
                        }
                        Err(error) => Some(Stage::Failed(error)),
                    };
                    true
                }
                Ok(None) => true,
                Err(TryRecvError::Empty) => {
                    self.stage = Some(Stage::Picking {
                        receiver,
                        archive,
                        profile,
                        report,
                    });
                    false
                }
                Err(TryRecvError::Disconnected) => {
                    self.stage = Some(Stage::Failed("pack picker stopped unexpectedly".into()));
                    true
                }
            },
            Stage::Applying {
                receiver,
                destination,
            } => match receiver.try_recv() {
                Ok(Ok(result)) => {
                    let warnings = crate::shared_apply_warnings::lines_after_rollback(
                        &result.apply,
                        result.rollback.as_ref(),
                    );
                    self.stage = Some(Stage::Applied {
                        result: result.apply,
                        rollback: result.rollback,
                        warnings,
                        destination,
                    });
                    true
                }
                Ok(Err(error)) => {
                    self.stage = Some(Stage::Failed(error));
                    true
                }
                Err(TryRecvError::Empty) => {
                    self.stage = Some(Stage::Applying {
                        receiver,
                        destination,
                    });
                    false
                }
                Err(TryRecvError::Disconnected) => {
                    self.stage = Some(Stage::Failed("install worker stopped unexpectedly".into()));
                    true
                }
            },
            Stage::RollingBack(receiver) => match receiver.try_recv() {
                Ok(Ok(result)) => {
                    self.stage = if result.status == SharedApplyStatus::Success {
                        None
                    } else {
                        let mut detail = format!("Undo did not complete ({:?}).", result.status);
                        for line in rollback_problem_lines(&result.preview) {
                            detail.push('\n');
                            detail.push_str(&line);
                        }
                        Some(Stage::Failed(detail))
                    };
                    true
                }
                Ok(Err(error)) => {
                    self.stage = Some(Stage::Failed(error));
                    true
                }
                Err(TryRecvError::Empty) => {
                    self.stage = Some(Stage::RollingBack(receiver));
                    false
                }
                Err(TryRecvError::Disconnected) => {
                    self.stage = Some(Stage::Failed("undo worker stopped unexpectedly".into()));
                    true
                }
            },
            other => {
                self.stage = Some(other);
                false
            }
        }
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The install worker's result, worded from the recorded journal status:
/// only `Success` is called installed.
fn show_applied_summary(
    ui: &mut egui::Ui,
    result: &SharedApplyResult,
    rollback: Option<&SharedRollbackResult>,
    warnings: &[String],
    destination: &Path,
) {
    match result.journal.status {
        SharedApplyStatus::Success => {
            widgets::status_badge(ui, "Installed", widgets::StatusTone::Success)
        }
        SharedApplyStatus::Failed => {
            widgets::status_badge(ui, "Install failed", widgets::StatusTone::Blocked)
        }
        SharedApplyStatus::PartialFailure | SharedApplyStatus::DryRun => {
            widgets::status_badge(ui, "Install incomplete", widgets::StatusTone::Warning)
        }
    };
    for line in incomplete_install_lines(result, rollback) {
        ui.colored_label(ui.visuals().warn_fg_color, line);
    }
    if recovery_required(result, rollback) {
        widgets::status_badge(ui, "Recovery required", widgets::StatusTone::Blocked);
        for line in recovery_lines(result, rollback, destination) {
            ui.colored_label(ui.visuals().warn_fg_color, line);
        }
    }
    if let Some(failure) = &result.journal_failure {
        ui.colored_label(
            ui.visuals().warn_fg_color,
            format!("The install history was not saved: {}", failure.detail),
        );
    }
    crate::shared_apply_warnings::show(ui, warnings);
}

/// The engine's classification of what this install (and any automatic
/// rollback) left at the destination. The page never infers publication
/// from outcomes or failure wording.
fn destination_outcome(
    result: &SharedApplyResult,
    rollback: Option<&SharedRollbackResult>,
) -> SharedDestinationOutcome {
    shared_destination_outcome(result, rollback)
}

/// Each journal entry's destination state, ignoring any rollback: did this
/// entry's output reach the destination (or might it have)?
fn reached_destination(entry: &SharedApplyEntry) -> bool {
    shared_entry_destination(entry, None) != SharedEntryDestination::NothingPublished
}

/// What did and did not happen, for any status other than `Success`.
fn incomplete_install_lines(
    result: &SharedApplyResult,
    rollback: Option<&SharedRollbackResult>,
) -> Vec<String> {
    let status = result.journal.status;
    if status == SharedApplyStatus::Success {
        return Vec::new();
    }
    let entries = &result.journal.entries;
    let reached = entries
        .iter()
        .filter(|entry| reached_destination(entry))
        .count();
    let outcome = destination_outcome(result, rollback);
    let rollback_line = match (rollback, outcome) {
        (Some(rollback), SharedDestinationOutcome::Reversed)
            if rollback.status != SharedApplyStatus::Success =>
        {
            format!(
                "Automatic rollback reversed every file from this pack, but it did not finish cleanly ({:?}), so its record may not have been saved. Check the destination before using this profile.",
                rollback.status
            )
        }
        (None, SharedDestinationOutcome::Reversed) => {
            "A file from this pack was written, failed its check, and EmuWiz put your previous file back, so there is nothing to undo. Check its permissions before using this profile.".to_string()
        }
        (_, SharedDestinationOutcome::Reversed) => {
            "Automatic rollback completed and reversed this install's recorded changes, so there is nothing to undo.".to_string()
        }
        (Some(rollback), _) if rollback.status != SharedApplyStatus::Success => format!(
            "Automatic rollback did not complete ({:?}), so some files may still come from this pack. Check the destination before using this profile.",
            rollback.status
        ),
        (
            Some(_),
            SharedDestinationOutcome::PublishedNeedsRecovery | SharedDestinationOutcome::Uncertain,
        ) => {
            "Automatic rollback reversed the files it could, but at least one file it cannot reverse may still come from this pack. Check the destination before using this profile.".to_string()
        }
        (_, SharedDestinationOutcome::NothingPublished) => {
            "No file from this pack reached the destination, so there is nothing to undo.".to_string()
        }
        (None, SharedDestinationOutcome::Uncertain) => "Automatic rollback did not run, and EmuWiz cannot confirm whether files from this pack are in place. Check the destination before using this profile.".to_string(),
        _ => "Automatic rollback did not run, so the files written before the failure are still in place. Check the destination before using this profile.".to_string(),
    };
    vec![
        format!(
            "The install did not complete ({status:?}): {reached} of {} file(s) were written or may have been changed on disk.",
            entries.len()
        ),
        rollback_line,
    ]
}

/// Files that may come from this pack and were not reversed, as the engine
/// classifies them (definitely published, or uncertain).
fn recovery_required(result: &SharedApplyResult, rollback: Option<&SharedRollbackResult>) -> bool {
    matches!(
        destination_outcome(result, rollback),
        SharedDestinationOutcome::PublishedNeedsRecovery | SharedDestinationOutcome::Uncertain
    )
}

/// Entries still needing recovery: published or uncertain, not reversed.
fn unrecovered_entries<'a>(
    result: &'a SharedApplyResult,
    rollback: Option<&'a SharedRollbackResult>,
) -> impl Iterator<Item = &'a SharedApplyEntry> + 'a {
    result
        .journal
        .entries
        .iter()
        .enumerate()
        .filter(move |(index, entry)| {
            let rollback_entry = rollback.and_then(|value| value.preview.entries.get(*index));
            matches!(
                shared_entry_destination(entry, rollback_entry),
                SharedEntryDestination::NeedsRecovery
                    | SharedEntryDestination::Uncertain
                    | SharedEntryDestination::Published
            )
        })
        .map(|(_, entry)| entry)
}
/// What Undo this page may open for a finished install worker.
#[derive(Debug, PartialEq, Eq)]
enum UndoChoice {
    /// A recorded successful install.
    Undo,
    /// An install that needs recovery. Undo first re-reads the journal and
    /// every file, and the core refuses it unless each file is still exactly
    /// as the install or the failed rollback left it.
    CheckUndo,
    /// Nothing to undo: nothing was written, automatic rollback already
    /// reversed it, or no journal was saved.
    None,
}

fn undo_choice(result: &SharedApplyResult, rollback: Option<&SharedRollbackResult>) -> UndoChoice {
    if result.journal_path.is_none() {
        UndoChoice::None
    } else if result.journal.status == SharedApplyStatus::Success {
        UndoChoice::Undo
    } else if recovery_required(result, rollback)
        && unrecovered_entries(result, rollback).all(shared_rollback_can_reverse)
    {
        // Only when the core's rollback can reverse every file left in place;
        // otherwise a "successful" Undo would leave a file behind.
        UndoChoice::CheckUndo
    } else {
        UndoChoice::None
    }
}

/// Where each file that reached the destination stands, and what the user can
/// do by hand.
fn recovery_lines(
    result: &SharedApplyResult,
    rollback: Option<&SharedRollbackResult>,
    destination: &Path,
) -> Vec<String> {
    let mut lines = vec![format!(
        "This install was not fully reversed. Destination folder: {}",
        destination.display()
    )];
    for (index, entry) in result.journal.entries.iter().enumerate() {
        if !reached_destination(entry) {
            continue;
        }
        let plan = &entry.plan_entry;
        let path =
            Path::new(&plan.destination_root.display).join(&plan.destination_relative_path.display);
        let rolled_back = rollback.and_then(|rollback| rollback.preview.entries.get(index));
        let restored = shared_entry_destination(entry, rolled_back)
            == SharedEntryDestination::RestoredAfterFailedCheck;
        let line = match rolled_back.map(|entry| entry.outcome) {
            _ if restored => {
                "failed its check, and EmuWiz put your previous file back (check its permissions)."
                    .to_string()
            }
            Some(SharedRollbackOutcome::RestoredBackup) => {
                "your original was restored by automatic rollback.".to_string()
            }
            Some(SharedRollbackOutcome::RemovedInstalledFile) => {
                "the pack's file was removed by automatic rollback.".to_string()
            }
            outcome => {
                let replaced = match entry.outcome {
                    SharedApplyOutcome::ReplacedExisting => true,
                    SharedApplyOutcome::InstalledNew => false,
                    _ => entry.destination_existed_before_apply == Some(true),
                };
                let state = match (replaced || entry.backup_path.is_some(), &entry.backup_path) {
                    (_, Some(backup)) => format!(
                        "may still be the pack's file; your original is kept in EmuWiz's backup at {}",
                        backup.display
                    ),
                    (true, None) => {
                        "may still be the pack's file, and no backup of your original was recorded"
                            .to_string()
                    }
                    _ => "may still be the pack's file; it did not exist before this install"
                        .to_string(),
                };
                let rollback = match (outcome, rolled_back.and_then(|e| e.failure.as_ref())) {
                    (_, Some(failure)) => format!(" Rollback: {}", failure.detail),
                    (Some(outcome), None) => format!(" Rollback: {outcome:?}."),
                    (None, None) => String::new(),
                };
                format!("{state}.{rollback}")
            }
        };
        lines.push(format!("{}: {line}", path.display()));
    }
    let undo_can_help = unrecovered_entries(result, rollback).all(shared_rollback_can_reverse);
    lines.push(if result.journal_path.is_some() && !undo_can_help {
        "Undo cannot reverse every file above from the install record. Restore or remove the files above by hand.".to_string()
    } else if result.journal_path.is_some() {
        "Check Undo re-reads the install record and these files, and runs only if every file is still as EmuWiz left it. Otherwise, restore or remove the files above by hand.".to_string()
    } else {
        "No install record was saved, so Undo is not possible. Restore or remove the files above by hand.".to_string()
    });
    lines
}

/// The files that stop Undo, with where they are and why.
fn rollback_problem_lines(preview: &SharedRollbackPreview) -> Vec<String> {
    preview
        .entries
        .iter()
        .filter(|entry| {
            !matches!(
                entry.outcome,
                SharedRollbackOutcome::Available
                    | SharedRollbackOutcome::NoChangeRequired
                    | SharedRollbackOutcome::RemovedInstalledFile
                    | SharedRollbackOutcome::RestoredBackup
            )
        })
        .map(|entry| {
            let file = entry
                .destination
                .as_ref()
                .map_or_else(|| "Install record".to_string(), |path| path.display.clone());
            let mut line = format!("{file}: {:?}.", entry.outcome);
            if let Some(backup) = &entry.backup {
                line.push_str(&format!(
                    " Your original is kept in EmuWiz's backup at {}.",
                    backup.display
                ));
            }
            if let Some(failure) = &entry.failure {
                line.push_str(&format!(" {}", failure.detail));
            }
            line
        })
        .collect()
}

pub(crate) fn show_pcsx2_texture_mod_panel(
    ui: &mut egui::Ui,
    state: &mut Pcsx2TextureModPageState,
    archive: &Path,
    profile: &Pcsx2Profile,
    same_copy: &SameCopy,
    report: Option<&GameIdentityReport>,
) {
    state.sync(archive, profile);
    widgets::section_header(
        ui,
        "PCSX2 Texture Mods",
        Some(
            "Inspect a bounded texture pack, preview exact changes, then install or undo through the shared transaction journal.",
        ),
    );
    widgets::card(ui, |ui| {
        ui.label(format!("Profile: {}", profile.provenance));
        if let Some(report) = report {
            match verified_pcsx2_texture_identity(archive, report) {
                Ok(identity) => ui.label(format!("Verified PS2 identity: {}", identity.serial)),
                Err(error) => {
                    ui.colored_label(egui::Color32::YELLOW, format!("Apply unavailable: {error}"))
                }
            };
        } else {
            ui.colored_label(
                egui::Color32::YELLOW,
                "Apply unavailable until verified PS2 identity evidence is available.",
            );
        }
        if state.is_busy() {
            ui.label("Working…");
            return;
        }
        match state.stage.take() {
            None => {
                if widgets::action_button(ui, "Choose pack", widgets::ActionStyle::Primary, true)
                    .clicked()
                {
                    let (sender, receiver) = mpsc::channel();
                    std::thread::spawn(move || {
                        let _ = sender.send(rfd::FileDialog::new().pick_folder());
                    });
                    state.planned_copy = Some(same_copy.clone());
                    state.stage = Some(Stage::Picking {
                        receiver,
                        archive: archive.to_path_buf(),
                        profile: profile.clone(),
                        report: report.cloned(),
                    });
                }
            }
            Some(Stage::Failed(detail)) => {
                ui.colored_label(egui::Color32::RED, detail);
                if widgets::action_button(ui, "Start over", widgets::ActionStyle::Quiet, true)
                    .clicked()
                {
                    state.stage = None;
                }
            }
            Some(Stage::Preview {
                plan,
                transaction,
                destination,
            }) => {
                ui.label(format!("Pack: {}", plan.inspection.source_root.display()));
                ui.label(format!("Destination: {}", destination.display()));
                ui.label(format!("{} file(s), {} bytes · {} create · {} replace · {} already installed · {} conflict(s)", plan.inspection.files.len(), plan.inspection.total_bytes, plan.create_count(), plan.replace_count(), plan.already_installed_count(), plan.conflict_count()));
                if widgets::action_button(
                    ui,
                    "Confirm install",
                    widgets::ActionStyle::Primary,
                    plan.is_applyable(),
                )
                .clicked()
                {
                    state.stage = Some(spawn_apply(
                        transaction,
                        destination,
                        state.planned_copy.clone(),
                        state.find_play_copy.unwrap_or_else(default_find),
                    ));
                } else {
                    state.stage = Some(Stage::Preview {
                        plan,
                        transaction,
                        destination,
                    });
                }
            }
            Some(Stage::Applied {
                result,
                rollback,
                warnings,
                destination,
            }) => {
                show_applied_summary(ui, &result, rollback.as_ref(), &warnings, &destination);
                let choice = undo_choice(&result, rollback.as_ref());
                let undo_label = match choice {
                    UndoChoice::Undo => Some("Undo"),
                    UndoChoice::CheckUndo => Some("Check Undo"),
                    UndoChoice::None => None,
                };
                let undo = undo_label.is_some_and(|label| {
                    widgets::action_button(ui, label, widgets::ActionStyle::Destructive, true)
                        .clicked()
                });
                let start_over = result.journal.status != SharedApplyStatus::Success
                    && widgets::action_button(ui, "Start over", widgets::ActionStyle::Quiet, true)
                        .clicked();
                let journal = result.journal_path.clone();
                let back = Stage::Applied {
                    result,
                    rollback,
                    warnings,
                    destination: destination.clone(),
                };
                state.stage = match (undo, journal) {
                    (true, Some(journal)) => match default_shared_backup_root() {
                        Ok(backup_root) => {
                            Some(undo_preview(&journal, destination, &backup_root, back))
                        }
                        Err(error) => Some(Stage::Failed(error.detail)),
                    },
                    // The stage stays empty, which starts over.
                    _ if start_over => None,
                    _ => Some(back),
                };
            }
            Some(Stage::RollbackPreview {
                preview,
                destination,
                back,
            }) => {
                if preview.available {
                    ui.label(
                        "Undo removes only unchanged EmuWiz-created files and restores safe backups.",
                    );
                } else {
                    widgets::status_badge(ui, "Undo refused", widgets::StatusTone::Blocked);
                    ui.label(
                        "Nothing was changed: these files are not as EmuWiz left them, so Undo cannot safely reverse them. Restore or remove them by hand.",
                    );
                    for line in rollback_problem_lines(&preview) {
                        ui.colored_label(ui.visuals().warn_fg_color, line);
                    }
                }
                if widgets::action_button(
                    ui,
                    "Confirm undo",
                    widgets::ActionStyle::Destructive,
                    preview.available,
                )
                .clicked()
                {
                    state.stage = Some(spawn_rollback(preview));
                } else if widgets::action_button(ui, "Back", widgets::ActionStyle::Quiet, true)
                    .clicked()
                {
                    state.stage = Some(*back);
                } else {
                    state.stage = Some(Stage::RollbackPreview {
                        preview,
                        destination,
                        back,
                    });
                }
            }
            Some(other) => {
                state.stage = Some(other);
            }
        }
    });
}

/// Undo always starts from the core's own preview of the saved journal,
/// which re-reads every file and backup; the page never decides on its own.
fn undo_preview(journal: &Path, destination: PathBuf, backup_root: &Path, back: Stage) -> Stage {
    Stage::RollbackPreview {
        preview: preview_shared_rollback(journal, &destination, backup_root),
        destination,
        back: Box::new(back),
    }
}

/// The texture-pack panel for the PCSX2 Play uses: the answer comes from a
/// worker with Play's own inputs (managed AppImages, the saved choice).
/// Until it arrives the panel says it is checking; any answer but one copy
/// is explained and nothing is offered. Returns whether "Open Emulator
/// Setup" was pressed.
pub(crate) fn show_for_play_copy(
    ui: &mut egui::Ui,
    state: &mut Pcsx2TextureModPageState,
    archive: &Path,
    report: Option<&GameIdentityReport>,
) -> bool {
    let find = state.find_play_copy.unwrap_or_else(default_find);
    let answer = state.play_copy.answer(std::time::Instant::now(), find);
    if state.play_copy.is_running() {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(150));
    }
    match answer {
        None => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Checking which PCSX2 Play uses…");
            });
            false
        }
        Some(PlayCopy::Exact(profile, same_copy)) => {
            show_pcsx2_texture_mod_panel(ui, state, archive, &profile, &same_copy, report);
            false
        }
        Some(other) => play_copy::show_unanswered(ui, "PCSX2", &other),
    }
}

/// Installs on a worker, after checking there that Play still uses the
/// PCSX2 (`find`) the pack was chosen for; otherwise nothing is written.
fn spawn_apply(
    plan: SharedTransactionPlan,
    destination: PathBuf,
    planned: Option<SameCopy>,
    find: impl FnOnce() -> PlayCopy<Pcsx2Profile> + Send + 'static,
) -> Stage {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let result = install_if_still_the_copy(&plan, planned.as_ref(), &find(), || {
            let history_root = default_shared_history_root().map_err(|e| e.detail)?;
            let backup_root = default_shared_backup_root().map_err(|e| e.detail)?;
            Ok((history_root, backup_root))
        });
        let _ = sender.send(result);
    });
    Stage::Applying {
        receiver,
        destination,
    }
}

/// The install worker's body: refuses, writing nothing, unless `now` is
/// still the copy `planned` (folder and program) the pack was chosen for.
/// `roots` gives the history and backup folders.
fn install_if_still_the_copy(
    plan: &SharedTransactionPlan,
    planned: Option<&SameCopy>,
    now: &PlayCopy<Pcsx2Profile>,
    roots: impl FnOnce() -> Result<(PathBuf, PathBuf), String>,
) -> Result<Pcsx2TexturePackApplyResult, String> {
    let planned = planned.ok_or_else(|| play_copy::changed_sentence("PCSX2"))?;
    play_copy::still_the_copy("PCSX2", planned, now)?;
    let (history_root, backup_root) = roots()?;
    Ok(execute_pcsx2_texture_pack_apply(
        plan,
        &SharedApplyOptions {
            dry_run: false,
            confirmation: Some(SharedApplyConfirmation {
                plan_id: plan.plan_id.clone(),
                general_approved: true,
                replacement_approved: true,
            }),
            operation_id: generate_shared_operation_id(),
            timestamp_unix_seconds: self::now(),
            current_context: plan.context.clone(),
            history_root,
            backup_root,
        },
    ))
}

fn spawn_rollback(preview: SharedRollbackPreview) -> Stage {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let result = (|| {
            let history_root = default_shared_history_root().map_err(|e| e.detail)?;
            let backup_root = default_shared_backup_root().map_err(|e| e.detail)?;
            Ok::<_, String>(execute_shared_rollback(
                &preview,
                &SharedRollbackOptions {
                    confirmation: SharedRollbackConfirmation {
                        preview_id: preview.preview_id.clone(),
                        approved: true,
                    },
                    rollback_operation_id: generate_shared_operation_id(),
                    timestamp_unix_seconds: now(),
                    history_root,
                    backup_root,
                },
            ))
        })();
        let _ = sender.send(result);
    });
    Stage::RollingBack(receiver)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared_apply_warnings::test_support::*;
    use archivefs_core::patch_manager::{
        Pcsx2InstallationType, Pcsx2ProfileScope, SharedApplyFailure, SharedApplyFailureKind,
        SharedPublicationState,
    };

    const ARCHIVE: &str = "/disposable/game.iso";

    fn profile() -> Pcsx2Profile {
        Pcsx2Profile {
            profile_id: "pcsx2-disposable".into(),
            installation_type: Pcsx2InstallationType::Native,
            scope: Pcsx2ProfileScope::User,
            configuration_path: PathBuf::from("/disposable/PCSX2"),
            provenance: "test fixture",
            eligible: true,
            blockers: Vec::new(),
            patch_directories: Vec::new(),
            configuration_identity: None,
            executable_candidates: Vec::new(),
        }
    }

    /// What makes the fixture profile the copy Play uses.
    fn copy() -> SameCopy {
        SameCopy {
            folder: PathBuf::from("/disposable/PCSX2"),
            program: PathBuf::from("/disposable/bin/pcsx2-qt"),
            launch: archivefs_core::launch::installation::LaunchInstallation::Native,
            data: None,
        }
    }

    /// The page after the install worker reported `apply` and `rollback`.
    fn state_after(
        apply: SharedApplyResult,
        rollback: Option<SharedRollbackResult>,
    ) -> Pcsx2TextureModPageState {
        let (sender, receiver) = mpsc::channel();
        sender
            .send(Ok(Pcsx2TexturePackApplyResult { apply, rollback }))
            .unwrap();
        let mut state = Pcsx2TextureModPageState {
            key: Some((PathBuf::from(ARCHIVE), profile().profile_id)),
            stage: Some(Stage::Applying {
                receiver,
                destination: PathBuf::from("/disposable/destination"),
            }),
            ..Default::default()
        };
        assert!(state.poll());
        assert!(matches!(state.stage, Some(Stage::Applied { .. })));
        state
    }

    /// One frame of the whole panel, as the user sees it.
    fn panel_text(state: &mut Pcsx2TextureModPageState) -> String {
        let profile = profile();
        render(|ui| {
            show_pcsx2_texture_mod_panel(ui, state, Path::new(ARCHIVE), &profile, &copy(), None)
        })
    }

    fn panel_after(apply: SharedApplyResult, rollback: Option<SharedRollbackResult>) -> String {
        panel_text(&mut state_after(apply, rollback))
    }

    fn journalled(mut result: SharedApplyResult) -> SharedApplyResult {
        result.journal_path = Some(PathBuf::from("/disposable/history/op.json"));
        result
    }

    /// Nothing was written: the status the engine records when it stops
    /// before the first file.
    fn failed_result() -> SharedApplyResult {
        let mut result = warned_result();
        result.journal.status = SharedApplyStatus::Failed;
        result.journal.entries[0].outcome = SharedApplyOutcome::WriteFailed;
        // The engine proved nothing was published (a refusal before the
        // rename); other tests set the publication state they need.
        result.journal.entries[0].publication = SharedPublicationState::NotPublished;
        result.journal.entries[0].warnings.clear();
        result
    }

    fn assert_not_installed(text: &str) {
        assert!(!text.contains("Installed"), "{text}");
        assert!(text.contains("Start over"), "{text}");
    }

    fn assert_no_undo(text: &str) {
        assert!(!text.contains("Undo"), "{text}");
    }

    const LIVE_FILE: &str = "/disposable/destination/pack/replaced.bin";
    const BACKUP: &str = "/disposable/backups/replaced.bin";

    fn with_backup(mut result: SharedApplyResult) -> SharedApplyResult {
        result.journal.entries[0].backup_path = Some(
            archivefs_core::patch_manager::SharedTransactionPath::from_path(Path::new(BACKUP)),
        );
        result
    }

    fn assert_recovery_required(text: &str) {
        assert!(text.contains("Recovery required"), "{text}");
        assert!(
            text.contains("Destination folder: /disposable/destination"),
            "{text}"
        );
        assert!(
            text.contains(&format!(
                "{LIVE_FILE}: may still be the pack's file; your original is kept in EmuWiz's backup at {BACKUP}"
            )),
            "{text}"
        );
        assert!(!text.contains("reversed this install"), "{text}");
    }

    #[test]
    fn a_successful_install_is_installed_and_offers_undo() {
        let result = journalled(warned_result());
        assert_eq!(undo_choice(&result, None), UndoChoice::Undo);
        let text = panel_after(result, None);
        assert!(text.contains("Installed"), "{text}");
        assert!(text.contains("Undo"), "{text}");
        assert!(!text.contains("Check Undo"), "{text}");
        assert!(!text.contains("did not complete"), "{text}");
        assert!(!text.contains("Recovery required"), "{text}");
        assert!(!text.contains("Start over"), "{text}");
        assert_shows_warning(&text);
    }

    #[test]
    fn a_rolled_back_partial_install_is_not_installed_and_cannot_be_undone_again() {
        let result = journalled(with_backup(partly_failed_result()));
        let rollback = succeeded_rollback();
        assert_eq!(undo_choice(&result, Some(&rollback)), UndoChoice::None);
        let text = panel_after(result, Some(rollback));
        assert_not_installed(&text);
        assert_no_undo(&text);
        assert!(text.contains("Install incomplete"), "{text}");
        assert!(text.contains("PartialFailure"), "{text}");
        assert!(
            text.contains("1 of 1 file(s) were written or may have been changed on disk"),
            "{text}"
        );
        assert!(
            text.contains(
                "Automatic rollback completed and reversed this install's recorded changes"
            ),
            "{text}"
        );
        assert!(!text.contains("Recovery required"), "{text}");
        // #280's per-file rollback wording is kept.
        assert_rollback_succeeded(&text);
    }

    #[test]
    fn a_failed_automatic_rollback_requires_recovery_and_offers_a_checked_undo() {
        let result = journalled(with_backup(partly_failed_result()));
        let mut rollback = failed_rollback();
        rollback.preview.entries[0].failure = Some(SharedApplyFailure {
            kind: SharedApplyFailureKind::WriteFailed,
            path: None,
            detail: "restore write failed".into(),
        });
        assert_eq!(undo_choice(&result, Some(&rollback)), UndoChoice::CheckUndo);
        let text = panel_after(result, Some(rollback));
        assert_not_installed(&text);
        assert!(
            text.contains("Automatic rollback did not complete (Failed)"),
            "{text}"
        );
        assert_recovery_required(&text);
        assert!(text.contains("Rollback: restore write failed"), "{text}");
        assert!(text.contains("Check Undo"), "{text}");
        assert!(
            text.contains("runs only if every file is still as EmuWiz left it"),
            "{text}"
        );
        assert_rollback_failed(&text);
    }

    #[test]
    fn a_partly_finished_rollback_reports_each_files_own_outcome() {
        let mut result = journalled(with_backup(partly_failed_result()));
        let mut created = result.journal.entries[0].clone();
        created.plan_entry.destination_relative_path =
            archivefs_core::patch_manager::SharedTransactionPath::from_path(Path::new(
                "pack/new.bin",
            ));
        created.outcome = SharedApplyOutcome::InstalledNew;
        created.backup_path = None;
        created.warnings.clear();
        result.journal.entries.push(created);
        let mut rollback = succeeded_rollback();
        rollback.status = SharedApplyStatus::PartialFailure;
        let mut retained = rollback.preview.entries[0].clone();
        retained.destination = Some(
            archivefs_core::patch_manager::SharedTransactionPath::from_path(Path::new(
                "/disposable/destination/pack/new.bin",
            )),
        );
        retained.outcome = SharedRollbackOutcome::Retained;
        rollback.preview.entries.push(retained);
        assert_eq!(undo_choice(&result, Some(&rollback)), UndoChoice::CheckUndo);
        let text = panel_after(result, Some(rollback));
        assert_not_installed(&text);
        assert!(text.contains("Recovery required"), "{text}");
        assert!(
            text.contains(&format!(
                "{LIVE_FILE}: your original was restored by automatic rollback."
            )),
            "{text}"
        );
        assert!(
            text.contains(
                "/disposable/destination/pack/new.bin: may still be the pack's file; it did not exist before this install. Rollback: Retained."
            ),
            "{text}"
        );
        assert!(text.contains("Check Undo"), "{text}");
    }

    #[test]
    fn an_unknown_rollback_outcome_requires_recovery() {
        let result = journalled(with_backup(partly_failed_result()));
        assert_eq!(undo_choice(&result, None), UndoChoice::CheckUndo);
        let text = panel_after(result, None);
        assert_not_installed(&text);
        assert!(
            text.contains(
                "Automatic rollback did not run, so the files written before the failure are still in place"
            ),
            "{text}"
        );
        assert_recovery_required(&text);
        assert!(text.contains("Check Undo"), "{text}");
        assert_rollback_did_not_run(&text);
    }

    #[test]
    fn without_a_saved_journal_recovery_is_manual() {
        let mut result = with_backup(partly_failed_result());
        result.journal_failure = Some(SharedApplyFailure {
            kind: SharedApplyFailureKind::JournalFailed,
            path: None,
            detail: "disk full".into(),
        });
        assert_eq!(undo_choice(&result, None), UndoChoice::None);
        let text = panel_after(result, None);
        assert_not_installed(&text);
        assert_recovery_required(&text);
        assert!(
            text.contains("The install history was not saved: disk full"),
            "{text}"
        );
        assert!(
            text.contains("No install record was saved, so Undo is not possible"),
            "{text}"
        );
        assert!(!text.contains("Check Undo"), "{text}");
    }

    #[test]
    fn a_failed_install_that_wrote_nothing_needs_no_recovery() {
        let result = journalled(failed_result());
        assert_eq!(undo_choice(&result, None), UndoChoice::None);
        let text = panel_after(result, None);
        assert_not_installed(&text);
        assert_no_undo(&text);
        assert!(text.contains("Install failed"), "{text}");
        assert!(
            text.contains("0 of 1 file(s) were written or may have been changed on disk"),
            "{text}"
        );
        assert!(
            text.contains("No file from this pack reached the destination"),
            "{text}"
        );
        assert!(!text.contains("Recovery required"), "{text}");
    }

    /// The core can report WriteFailed after the pack's file already replaced
    /// the live file (its durable checkpoint failed). With one file the status
    /// is Failed, so automatic rollback never runs: the page must still say
    /// recovery is required, name the backup, and offer the gated Check Undo.
    #[test]
    fn a_write_failure_after_the_file_was_replaced_requires_recovery() {
        let mut result = with_backup(journalled(failed_result()));
        result.journal.entries[0].publication = SharedPublicationState::PublishedThenFailed;
        // The wording of the failure is irrelevant: only the structured
        // publication state decides.
        result.journal.entries[0].failures.push(SharedApplyFailure {
            kind: SharedApplyFailureKind::JournalFailed,
            path: None,
            detail: "any wording at all".into(),
        });
        // Core rollback treats this entry as NoChangeRequired, so the page
        // must not offer a Check Undo that can never act.
        assert_eq!(undo_choice(&result, None), UndoChoice::None);
        let text = panel_after(result, None);
        assert_not_installed(&text);
        assert_recovery_required(&text);
        assert!(
            text.contains("1 of 1 file(s) were written or may have been changed on disk"),
            "{text}"
        );
        assert!(
            !text.contains("No file from this pack reached the destination"),
            "{text}"
        );
        assert!(text.contains(BACKUP), "{text}");
        assert!(
            text.contains("Undo cannot reverse every file above from the install record"),
            "{text}"
        );
        assert!(!text.contains("Check Undo"), "{text}");
    }

    /// A refusal before publication leaves a temporary path in the journal
    /// (the temporary file was removed) and the destination untouched.
    #[test]
    fn a_clean_write_refusal_with_a_temporary_path_needs_no_recovery() {
        let mut result = journalled(failed_result());
        result.journal.entries[0].temporary_path = Some(
            archivefs_core::patch_manager::SharedTransactionPath::from_path(Path::new(
                "/disposable/destination/pack/.tmp",
            )),
        );
        result.journal.entries[0].failures.push(SharedApplyFailure {
            kind: SharedApplyFailureKind::WriteFailed,
            path: None,
            detail: "atomic destination write failed".into(),
        });
        assert_eq!(undo_choice(&result, None), UndoChoice::None);
        let text = panel_after(result, None);
        assert!(
            text.contains("No file from this pack reached the destination"),
            "{text}"
        );
        assert!(!text.contains("Recovery required"), "{text}");
    }

    /// A file published and then changed: core rollback previews it as
    /// DestinationChanged, so recovery is manual and Check Undo is not offered.
    #[test]
    fn a_published_unverified_file_requires_manual_recovery() {
        let mut result = with_backup(journalled(failed_result()));
        result.journal.entries[0].outcome = SharedApplyOutcome::VerificationFailed;
        result.journal.entries[0].publication = SharedPublicationState::PublishedThenFailed;
        result.journal.entries[0].failures.push(SharedApplyFailure {
            kind: SharedApplyFailureKind::PublishedUnverified,
            path: None,
            detail: "changed straight afterwards".into(),
        });
        assert_eq!(undo_choice(&result, None), UndoChoice::None);
        let text = panel_after(result, None);
        assert_recovery_required(&text);
        assert!(!text.contains("Check Undo"), "{text}");
    }

    /// Two files: one installed, one replaced before its checkpoint failed.
    /// Automatic rollback reverses the first and counts the second as
    /// NoChangeRequired, so it reports Success while the second stays live.
    #[test]
    fn a_successful_rollback_does_not_hide_a_file_it_cannot_reverse() {
        let mut result = journalled(with_backup(partly_failed_result()));
        let mut installed = result.journal.entries[0].clone();
        installed.plan_entry.destination_relative_path =
            archivefs_core::patch_manager::SharedTransactionPath::from_path(Path::new(
                "pack/new.bin",
            ));
        installed.outcome = SharedApplyOutcome::WriteFailed;
        installed.backup_path = None;
        installed.destination_existed_before_apply = Some(false);
        installed.publication = SharedPublicationState::PublishedThenFailed;
        installed.failures = vec![SharedApplyFailure {
            kind: SharedApplyFailureKind::JournalFailed,
            path: None,
            detail: "reworded checkpoint failure".into(),
        }];
        result.journal.entries.push(installed);
        let rollback = succeeded_rollback();
        assert_eq!(undo_choice(&result, Some(&rollback)), UndoChoice::None);
        let text = panel_after(result, Some(rollback));
        assert_not_installed(&text);
        assert!(text.contains("Recovery required"), "{text}");
        assert!(
            text.contains(
                "pack/new.bin: may still be the pack's file; it did not exist before this install"
            ),
            "{text}"
        );
        assert!(!text.contains("nothing to undo"), "{text}");
        assert!(
            text.contains("at least one file it cannot reverse may still come from this pack"),
            "{text}"
        );
        assert!(!text.contains("Check Undo"), "{text}");
    }

    /// Published, failed its check, previous file restored by the engine.
    #[test]
    fn a_file_restored_after_a_failed_check_is_not_called_unwritten() {
        let mut result = with_backup(journalled(failed_result()));
        result.journal.entries[0].outcome = SharedApplyOutcome::VerificationFailed;
        result.journal.entries[0].publication = SharedPublicationState::PublishedThenRestored;
        assert_eq!(undo_choice(&result, None), UndoChoice::None);
        let text = panel_after(result, None);
        assert_not_installed(&text);
        assert!(!text.contains("Recovery required"), "{text}");
        assert!(
            text.contains("1 of 1 file(s) were written or may have been changed on disk"),
            "{text}"
        );
        assert!(
            text.contains("failed its check, and EmuWiz put your previous file back"),
            "{text}"
        );
        assert!(
            !text.contains("No file from this pack reached the destination"),
            "{text}"
        );
    }

    /// One file restored by the engine, another left published: the restored
    /// one is described as put back, not as possibly the pack's file.
    #[test]
    fn a_restored_file_beside_one_needing_recovery_is_described_truthfully() {
        let mut result = journalled(with_backup(partly_failed_result()));
        let mut restored = result.journal.entries[0].clone();
        restored.plan_entry.destination_relative_path =
            archivefs_core::patch_manager::SharedTransactionPath::from_path(Path::new(
                "pack/restored.bin",
            ));
        restored.outcome = SharedApplyOutcome::VerificationFailed;
        restored.publication = SharedPublicationState::PublishedThenRestored;
        result.journal.entries.push(restored);
        let text = panel_after(result, None);
        assert_recovery_required(&text);
        assert!(
            text.contains(
                "pack/restored.bin: failed its check, and EmuWiz put your previous file back"
            ),
            "{text}"
        );
        assert!(
            !text.contains("pack/restored.bin: may still be the pack's file"),
            "{text}"
        );
    }

    /// Every file reversed, but the rollback did not finish cleanly (its
    /// record may be unsaved): never "completed".
    #[test]
    fn a_reversing_rollback_that_did_not_finish_is_not_called_completed() {
        let result = journalled(with_backup(partly_failed_result()));
        let mut rollback = succeeded_rollback();
        rollback.status = SharedApplyStatus::PartialFailure;
        let text = panel_after(result, Some(rollback));
        assert!(!text.contains("Automatic rollback completed"), "{text}");
        assert!(text.contains("did not finish cleanly"), "{text}");
    }

    /// The engine cannot tell what is live: recovery is required and the
    /// page never claims that nothing was written.
    #[test]
    fn an_uncertain_publication_requires_recovery() {
        for state in [
            SharedPublicationState::Uncertain,
            // An older journal with no publication record.
            SharedPublicationState::NotRecorded,
        ] {
            let mut result = with_backup(journalled(failed_result()));
            result.journal.entries[0].publication = state;
            assert_eq!(undo_choice(&result, None), UndoChoice::None, "{state:?}");
            let text = panel_after(result, None);
            assert_not_installed(&text);
            assert_recovery_required(&text);
            assert!(
                text.contains("EmuWiz cannot confirm whether files from this pack are in place"),
                "{text}"
            );
            assert!(
                !text.contains("No file from this pack reached the destination"),
                "{text}"
            );
        }
    }

    #[test]
    fn a_refused_undo_changes_nothing_and_names_each_blocked_file() {
        let mut preview = rollback_with(
            SharedRollbackOutcome::DestinationChanged,
            SharedApplyStatus::Failed,
        )
        .preview;
        preview.available = false;
        preview.entries[0].backup = Some(
            archivefs_core::patch_manager::SharedTransactionPath::from_path(Path::new(BACKUP)),
        );
        let back = state_after(journalled(with_backup(partly_failed_result())), None)
            .stage
            .unwrap();
        let mut state = Pcsx2TextureModPageState {
            key: Some((PathBuf::from(ARCHIVE), profile().profile_id)),
            stage: Some(Stage::RollbackPreview {
                preview,
                destination: PathBuf::from("/disposable/destination"),
                back: Box::new(back),
            }),
            ..Default::default()
        };
        let text = panel_text(&mut state);
        assert!(text.contains("Undo refused"), "{text}");
        assert!(text.contains("Nothing was changed"), "{text}");
        assert!(
            text.contains(&format!(
                "{LIVE_FILE}: DestinationChanged. Your original is kept in EmuWiz's backup at {BACKUP}."
            )),
            "{text}"
        );
        assert!(text.contains("Back"), "{text}");
        // Nothing ran: the refused preview is still showing.
        assert!(matches!(
            state.stage,
            Some(Stage::RollbackPreview { ref preview, .. }) if !preview.available
        ));
    }

    #[test]
    fn a_failed_manual_undo_names_the_files_it_left() {
        let (sender, receiver) = mpsc::channel();
        let mut rollback = failed_rollback();
        rollback.preview.entries[0].failure = Some(SharedApplyFailure {
            kind: SharedApplyFailureKind::RollbackBlocked,
            path: None,
            detail: "This file could not be restored.".into(),
        });
        sender.send(Ok(rollback)).unwrap();
        let mut state = Pcsx2TextureModPageState {
            key: None,
            stage: Some(Stage::RollingBack(receiver)),
            ..Default::default()
        };
        assert!(state.poll());
        let Some(Stage::Failed(detail)) = state.stage else {
            panic!("expected a failure");
        };
        assert!(
            detail.contains("Undo did not complete (Failed)."),
            "{detail}"
        );
        assert!(
            detail.contains(&format!(
                "{LIVE_FILE}: Failed. This file could not be restored."
            )),
            "{detail}"
        );
    }

    /// End to end through the real core, in disposable directories only: a
    /// genuine partial install, a genuine failed automatic rollback, then
    /// the page's recovery and the core's own Undo preview and rollback.
    mod end_to_end {
        use super::*;
        use archivefs_core::patch_manager::{
            Pcsx2TextureIdentity, set_test_replaced_checkpoint_fault,
            set_test_rollback_restore_fault,
        };
        use std::fs;

        const SERIAL: &str = "SLUS-12345";

        struct Fixture {
            _root: tempfile::TempDir,
            root: PathBuf,
        }

        impl Fixture {
            /// A two-file synthetic pack and a profile whose texture folder
            /// already holds different `a.png` and `b.webp`, so both entries
            /// are replacements with backups.
            fn new() -> Self {
                let dir = tempfile::tempdir().unwrap();
                let root = dir.path().to_path_buf();
                fs::create_dir(root.join("pack")).unwrap();
                fs::write(root.join("pack/a.png"), b"pack-a").unwrap();
                fs::write(root.join("pack/b.webp"), b"pack-b").unwrap();
                let fixture = Self { _root: dir, root };
                fs::create_dir_all(fixture.textures()).unwrap();
                fs::write(fixture.file("a.png"), b"original-a").unwrap();
                fs::write(fixture.file("b.webp"), b"original-b").unwrap();
                fixture
            }

            fn profile(&self) -> Pcsx2Profile {
                Pcsx2Profile {
                    configuration_path: self.root.join("config"),
                    ..profile()
                }
            }

            fn destination(&self) -> PathBuf {
                self.root.join("config/textures")
            }

            fn textures(&self) -> PathBuf {
                self.destination().join(SERIAL)
            }

            fn file(&self, name: &str) -> PathBuf {
                self.textures().join(name)
            }

            fn backups(&self) -> PathBuf {
                self.root.join("backups")
            }

            fn history(&self) -> PathBuf {
                self.root.join("history")
            }

            fn transaction(&self) -> SharedTransactionPlan {
                let plan = build_pcsx2_texture_pack_preview(&Pcsx2TexturePackPreviewRequest {
                    selected_pack: self.root.join("pack"),
                    source_root: self.root.join("pack"),
                    identity: Pcsx2TextureIdentity {
                        archive_path: self.root.join("game.iso"),
                        serial: SERIAL.into(),
                    },
                    profile: self.profile(),
                })
                .unwrap();
                assert_eq!(plan.replace_count(), 2);
                build_pcsx2_texture_pack_transaction_plan(
                    &plan,
                    &self.profile().profile_id,
                    &plan.inspection.source_root,
                )
                .unwrap()
            }

            fn apply(&self, plan: &SharedTransactionPlan) -> Pcsx2TexturePackApplyResult {
                execute_pcsx2_texture_pack_apply(
                    plan,
                    &SharedApplyOptions {
                        dry_run: false,
                        confirmation: Some(SharedApplyConfirmation {
                            plan_id: plan.plan_id.clone(),
                            general_approved: true,
                            replacement_approved: true,
                        }),
                        operation_id: generate_shared_operation_id(),
                        timestamp_unix_seconds: 1,
                        current_context: plan.context.clone(),
                        history_root: self.history(),
                        backup_root: self.backups(),
                    },
                )
            }

            /// `a.png` is replaced; `b.webp` changes on disk after the
            /// preview, so its Apply is refused: a real PartialFailure.
            /// `fail_rollback` makes the automatic rollback's restore fail.
            fn partial_install(&self, fail_rollback: bool) -> Pcsx2TexturePackApplyResult {
                let plan = self.transaction();
                fs::write(self.file("b.webp"), b"changed-b").unwrap();
                set_test_rollback_restore_fault(fail_rollback);
                let result = self.apply(&plan);
                set_test_rollback_restore_fault(false);
                assert_eq!(
                    result.apply.journal.status,
                    SharedApplyStatus::PartialFailure
                );
                result
            }

            /// The page after the real install worker's result arrived.
            fn page(&self, result: Pcsx2TexturePackApplyResult) -> Pcsx2TextureModPageState {
                let (sender, receiver) = mpsc::channel();
                sender.send(Ok(result)).unwrap();
                let mut state = Pcsx2TextureModPageState {
                    key: Some((PathBuf::from(ARCHIVE), self.profile().profile_id)),
                    stage: Some(Stage::Applying {
                        receiver,
                        destination: self.destination(),
                    }),
                    ..Default::default()
                };
                assert!(state.poll());
                state
            }

            fn text(&self, state: &mut Pcsx2TextureModPageState) -> String {
                let profile = self.profile();
                render(|ui| {
                    show_pcsx2_texture_mod_panel(
                        ui,
                        state,
                        Path::new(ARCHIVE),
                        &profile,
                        &copy(),
                        None,
                    )
                })
            }

            /// What Check Undo opens: the core's preview against the
            /// disposable backup folder.
            fn check_undo(&self, state: &mut Pcsx2TextureModPageState) {
                let Some(back @ Stage::Applied { .. }) = state.stage.take() else {
                    panic!("expected the applied stage");
                };
                let Stage::Applied {
                    ref result,
                    ref rollback,
                    ..
                } = back
                else {
                    unreachable!()
                };
                assert_eq!(
                    undo_choice(result, rollback.as_ref()),
                    UndoChoice::CheckUndo
                );
                let journal = result.journal_path.clone().unwrap();
                state.stage = Some(undo_preview(
                    &journal,
                    self.destination(),
                    &self.backups(),
                    back,
                ));
            }

            fn preview(state: &Pcsx2TextureModPageState) -> &SharedRollbackPreview {
                match &state.stage {
                    Some(Stage::RollbackPreview { preview, .. }) => preview,
                    _ => panic!("expected the Undo preview"),
                }
            }

            /// Every file under the texture folder, with its bytes.
            fn snapshot(&self) -> Vec<(String, Vec<u8>)> {
                let mut files: Vec<_> = fs::read_dir(self.textures())
                    .unwrap()
                    .map(|entry| {
                        let entry = entry.unwrap();
                        (
                            entry.file_name().to_string_lossy().into_owned(),
                            fs::read(entry.path()).unwrap(),
                        )
                    })
                    .collect();
                files.sort();
                files
            }

            fn backup_of_a(&self, result: &SharedApplyResult) -> PathBuf {
                result.journal.entries[0]
                    .backup_path
                    .as_ref()
                    .unwrap()
                    .to_path_buf()
                    .unwrap()
            }
        }

        fn files(pairs: &[(&str, &[u8])]) -> Vec<(String, Vec<u8>)> {
            pairs
                .iter()
                .map(|(name, bytes)| (name.to_string(), bytes.to_vec()))
                .collect()
        }

        /// The state a failed automatic rollback leaves, and the page for it.
        fn after_failed_rollback(fixture: &Fixture) -> (Pcsx2TextureModPageState, PathBuf) {
            let result = fixture.partial_install(true);
            let rollback = result.rollback.as_ref().expect("automatic rollback ran");
            assert_ne!(rollback.status, SharedApplyStatus::Success);
            assert_eq!(
                fixture.snapshot(),
                files(&[("a.png", b"pack-a"), ("b.webp", b"changed-b")])
            );
            let backup = fixture.backup_of_a(&result.apply);
            assert_eq!(fs::read(&backup).unwrap(), b"original-a");
            let mut state = fixture.page(result);
            let text = fixture.text(&mut state);
            assert!(!text.contains("Installed"), "{text}");
            assert!(text.contains("Install incomplete"), "{text}");
            assert!(text.contains("Recovery required"), "{text}");
            assert!(
                text.contains("Automatic rollback did not complete"),
                "{text}"
            );
            assert!(
                text.contains(&format!(
                    "{}: may still be the pack's file; your original is kept in EmuWiz's backup at {}",
                    fixture.file("a.png").display(),
                    backup.display()
                )),
                "{text}"
            );
            // b.webp was never written, so it is not listed as remaining.
            assert!(
                !text.contains(&format!("{}:", fixture.file("b.webp").display())),
                "{text}"
            );
            assert!(text.contains("Check Undo"), "{text}");
            (state, backup)
        }

        /// Real engine: every file's checkpoint fails right after its
        /// destination was replaced. The page reads the engine's recorded
        /// publication, so it must require recovery and never say nothing
        /// was written, whatever the failure detail says.
        /// Two copies of PCSX2: the pack goes into the one Play uses, and
        /// nothing is written when Play's copy changed after the pack was
        /// chosen, or when no single copy is chosen.
        #[test]
        fn a_pack_goes_only_into_the_copy_play_uses_and_never_after_it_changed() {
            let fixture = Fixture::new();
            let other = fixture.root.join("flatpak/config/PCSX2");
            fs::create_dir_all(other.join("textures")).unwrap();
            let chosen = SameCopy {
                folder: fixture.profile().configuration_path,
                ..copy()
            };
            let elsewhere = SameCopy {
                folder: other.clone(),
                program: PathBuf::from("/usr/bin/flatpak"),
                launch: archivefs_core::launch::installation::LaunchInstallation::Flatpak {
                    app_id: "net.pcsx2.PCSX2".into(),
                },
                data: None,
            };
            let plan = fixture.transaction();
            let roots = || -> Result<(PathBuf, PathBuf), String> {
                Ok((fixture.history(), fixture.backups()))
            };
            let other_copy = PlayCopy::Exact(
                Pcsx2Profile {
                    configuration_path: other.clone(),
                    ..profile()
                },
                elsewhere,
            );
            for now in [other_copy, PlayCopy::ChooseOne { copies: 2 }] {
                let refused = install_if_still_the_copy(&plan, Some(&chosen), &now, roots);
                assert_eq!(refused.err(), Some(play_copy::changed_sentence("PCSX2")));
            }
            assert_eq!(
                install_if_still_the_copy(
                    &plan,
                    None,
                    &PlayCopy::Exact(fixture.profile(), chosen.clone()),
                    roots
                )
                .err(),
                Some(play_copy::changed_sentence("PCSX2"))
            );
            assert_eq!(fs::read(fixture.file("a.png")).unwrap(), b"original-a");
            assert!(!fixture.history().exists());

            let installed = install_if_still_the_copy(
                &plan,
                Some(&chosen),
                &PlayCopy::Exact(fixture.profile(), chosen.clone()),
                roots,
            )
            .unwrap();
            assert_eq!(installed.apply.journal.status, SharedApplyStatus::Success);
            assert_eq!(fs::read(fixture.file("a.png")).unwrap(), b"pack-a");
            assert!(
                fs::read_dir(other.join("textures"))
                    .unwrap()
                    .next()
                    .is_none()
            );
        }
        #[test]
        fn a_checkpoint_failure_after_publication_requires_recovery() {
            let fixture = Fixture::new();
            let plan = fixture.transaction();
            set_test_replaced_checkpoint_fault(true);
            let result = fixture.apply(&plan);
            set_test_replaced_checkpoint_fault(false);
            assert_ne!(result.apply.journal.status, SharedApplyStatus::Success);
            assert!(
                result.apply.journal.entries.iter().all(|entry| {
                    entry.publication == SharedPublicationState::PublishedThenFailed
                })
            );
            // The pack's files are live; nothing repaired them.
            assert_eq!(
                fixture.snapshot(),
                files(&[("a.png", b"pack-a"), ("b.webp", b"pack-b")])
            );
            let backup = fixture.backup_of_a(&result.apply);
            let mut state = fixture.page(result);
            let text = fixture.text(&mut state);
            assert!(!text.contains("Installed"), "{text}");
            assert!(text.contains("Recovery required"), "{text}");
            assert!(
                !text.contains("No file from this pack reached the destination"),
                "{text}"
            );
            assert!(
                text.contains(&format!(
                    "{}: may still be the pack's file; your original is kept in EmuWiz's backup at {}",
                    fixture.file("a.png").display(),
                    backup.display()
                )),
                "{text}"
            );
            // The core's rollback cannot reverse these entries.
            assert!(!text.contains("Check Undo"), "{text}");
            assert!(
                text.contains("Undo cannot reverse every file above"),
                "{text}"
            );
            assert_eq!(fs::read(&backup).unwrap(), b"original-a");
        }

        #[test]
        fn a_successful_install_is_installed_with_undo() {
            let fixture = Fixture::new();
            let result = fixture.apply(&fixture.transaction());
            assert_eq!(result.apply.journal.status, SharedApplyStatus::Success);
            assert!(result.rollback.is_none());
            let text = fixture.text(&mut fixture.page(result));
            assert!(text.contains("Installed"), "{text}");
            assert!(text.contains("Undo"), "{text}");
            assert!(!text.contains("Recovery required"), "{text}");
            assert_eq!(
                fixture.snapshot(),
                files(&[("a.png", b"pack-a"), ("b.webp", b"pack-b")])
            );
        }

        #[test]
        fn a_fully_rolled_back_install_is_not_installed_and_offers_no_undo() {
            let fixture = Fixture::new();
            let result = fixture.partial_install(false);
            assert_eq!(
                result.rollback.as_ref().map(|r| r.status),
                Some(SharedApplyStatus::Success)
            );
            assert_eq!(
                fixture.snapshot(),
                files(&[("a.png", b"original-a"), ("b.webp", b"changed-b")])
            );
            let text = fixture.text(&mut fixture.page(result));
            assert!(!text.contains("Installed"), "{text}");
            assert!(!text.contains("Undo"), "{text}");
            assert!(!text.contains("Recovery required"), "{text}");
            assert!(
                text.contains("reversed this install's recorded changes"),
                "{text}"
            );
        }

        #[test]
        fn after_a_failed_rollback_a_retried_undo_restores_the_original_and_nothing_else() {
            let fixture = Fixture::new();
            let (mut state, _backup) = after_failed_rollback(&fixture);
            fixture.check_undo(&mut state);
            let text = fixture.text(&mut state);
            assert!(!text.contains("Undo refused"), "{text}");
            assert!(text.contains("Confirm undo"), "{text}");
            let preview = Fixture::preview(&state).clone();
            assert!(preview.available);
            let result = execute_shared_rollback(
                &preview,
                &SharedRollbackOptions {
                    confirmation: SharedRollbackConfirmation {
                        preview_id: preview.preview_id.clone(),
                        approved: true,
                    },
                    rollback_operation_id: generate_shared_operation_id(),
                    timestamp_unix_seconds: 2,
                    history_root: fixture.history(),
                    backup_root: fixture.backups(),
                },
            );
            assert_eq!(result.status, SharedApplyStatus::Success);
            // The original is back; the file Apply never touched keeps the
            // user's change; nothing else appeared.
            assert_eq!(
                fixture.snapshot(),
                files(&[("a.png", b"original-a"), ("b.webp", b"changed-b")])
            );
            let (sender, receiver) = mpsc::channel();
            sender.send(Ok(result)).unwrap();
            state.stage = Some(Stage::RollingBack(receiver));
            assert!(state.poll());
            assert!(
                state.stage.is_none(),
                "a finished Undo returns to the start"
            );
        }

        fn assert_refused(fixture: &Fixture, state: &mut Pcsx2TextureModPageState, outcome: &str) {
            let before = fixture.snapshot();
            fixture.check_undo(state);
            assert!(!Fixture::preview(state).available);
            let text = fixture.text(state);
            assert!(text.contains("Undo refused"), "{text}");
            assert!(text.contains("Nothing was changed"), "{text}");
            assert!(
                text.contains(&format!("{}: {outcome}.", fixture.file("a.png").display())),
                "{text}"
            );
            assert!(text.contains("Back"), "{text}");
            assert_eq!(fixture.snapshot(), before, "a refused Undo changed files");
        }

        #[test]
        fn a_missing_backup_refuses_undo_without_guessing() {
            let fixture = Fixture::new();
            let (mut state, backup) = after_failed_rollback(&fixture);
            fs::remove_file(&backup).unwrap();
            assert_refused(&fixture, &mut state, "BackupMissing");
            assert_eq!(fs::read(fixture.file("a.png")).unwrap(), b"pack-a");
        }

        #[test]
        fn a_modified_backup_refuses_undo_without_guessing() {
            let fixture = Fixture::new();
            let (mut state, backup) = after_failed_rollback(&fixture);
            fs::write(&backup, b"tampered").unwrap();
            assert_refused(&fixture, &mut state, "BackupChanged");
            assert_eq!(fs::read(&backup).unwrap(), b"tampered");
        }

        #[test]
        fn a_file_changed_after_the_failed_rollback_refuses_undo() {
            let fixture = Fixture::new();
            let (mut state, backup) = after_failed_rollback(&fixture);
            fs::write(fixture.file("a.png"), b"edited-by-user").unwrap();
            assert_refused(&fixture, &mut state, "DestinationChanged");
            assert_eq!(fs::read(&backup).unwrap(), b"original-a");
        }
    }
}
