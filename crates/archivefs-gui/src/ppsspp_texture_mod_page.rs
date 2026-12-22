//! PPSSPP texture replacement panel embedded in Cheats & Mods.

use crate::ui::components as widgets;
use archivefs_core::game_identity::GameIdentityReport;
use archivefs_core::patch_manager::{
    PpssppProfile, PpssppTextureIdentity, PpssppTexturePackApplyResult,
    PpssppTexturePackBuildRequest, PpssppTexturePackPlan, SharedApplyConfirmation,
    SharedApplyOptions, SharedApplyResult, SharedApplyStatus, SharedRollbackConfirmation,
    SharedRollbackOptions, SharedRollbackPreview, SharedRollbackResult,
    build_ppsspp_texture_pack_manifest, build_ppsspp_texture_pack_preview,
    build_ppsspp_texture_pack_transaction_plan, default_shared_backup_root,
    default_shared_history_root, execute_ppsspp_texture_pack_apply, execute_shared_rollback,
    generate_shared_operation_id, ppsspp_texture_destination_root, preview_shared_rollback,
    verified_ppsspp_texture_identity,
};
use eframe::egui;
use std::path::{Path, PathBuf};

use crate::emulator_setup::play_copy::{self, PlayCopy, PlayCopyLookup};
use crate::emulator_setup_overrides::EmulatorPathOverrides;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How long an answer to "which PPSSPP does Play use" is reused before a
/// worker asks again, so the filesystem probe does not run every frame.
#[cfg(test)]
const PROFILE_DISCOVERY_TTL: Duration = play_copy::LOOKUP_TTL;

/// Shown while a worker finds the PPSSPP Play uses.
pub(crate) const CHECKING_PLAY_COPY: &str = "Checking which PPSSPP Play uses…";

#[derive(Default)]
pub(crate) struct PpssppTextureModPageState {
    /// The game this state belongs to; any other game starts clean.
    key: Option<(PathBuf, String, String)>,
    source_root: Option<PathBuf>,
    plan: Option<PpssppTexturePackPlan>,
    transaction: Option<archivefs_core::patch_manager::SharedTransactionPlan>,
    applied: Option<SharedApplyResult>,
    rollback_preview: Option<SharedRollbackPreview>,
    error: Option<String>,
    /// Which PPSSPP Play uses, found on a worker.
    play_copy: PlayCopyLookup<PpssppProfile>,
    /// Setup's paths the answer was found with; the install re-checks with
    /// the same ones right before it writes.
    overrides: EmulatorPathOverrides,
    /// The one background job (folder picker, install or Undo) in flight.
    worker: Option<Receiver<Work>>,
}

/// Result of the single in-flight background job.
enum Work {
    Picked(Option<PathBuf>),
    /// The pack was read and its plan built off the window thread.
    Inspected(Result<Box<PpssppTexturePackPlan>, String>),
    Installed(Result<Box<PpssppTexturePackApplyResult>, String>),
    RolledBack(Result<SharedRollbackResult, String>),
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl PpssppTextureModPageState {
    /// The PPSSPP Play uses, found by a worker (never on the window
    /// thread) and asked again at most once per `PROFILE_DISCOVERY_TTL`.
    /// `None` until the first answer arrives. `find` runs on the worker.
    pub(crate) fn play_copy(
        &mut self,
        now: Instant,
        find: impl FnOnce() -> PlayCopy<PpssppProfile> + Send + 'static,
    ) -> Option<PlayCopy<PpssppProfile>> {
        self.play_copy.answer(now, find)
    }

    fn finish_rollback(&mut self, result: SharedRollbackResult) {
        self.rollback_preview = None; // Any retry needs a new filesystem review.
        if result.status == SharedApplyStatus::Success {
            self.applied = None;
            self.error = None;
        } else {
            self.error = Some(format!(
                "Undo did not complete: {:?}. The installed receipt was retained; review recovery before retrying.",
                result.status,
            ));
        }
    }

    pub(crate) fn reset(&mut self) {
        // A running job owns filesystem writes; never drop its receiver.
        if self.worker.is_none() {
            *self = Self::default();
        }
    }

    pub(crate) fn is_busy(&self) -> bool {
        self.worker.is_some()
    }

    /// Test support: queue a finished folder-picker result as the worker would.
    #[cfg(test)]
    pub(crate) fn queue_picked_for_test(&mut self, path: Option<PathBuf>) {
        let (sender, receiver) = mpsc::channel();
        sender.send(Work::Picked(path)).unwrap();
        self.worker = Some(receiver);
    }

    #[cfg(test)]
    pub(crate) fn source_root(&self) -> Option<&Path> {
        self.source_root.as_deref()
    }

    fn belongs_to(&self, archive_path: &Path, profile_id: &str, disc_id: &str) -> bool {
        self.key
            .as_ref()
            .is_some_and(|(a, p, d)| a == archive_path && p == profile_id && d == disc_id)
    }

    /// Drops a pack, plan or receipt that belongs to a different game. A
    /// running job is left alone (its game stays selected by the caller).
    fn sync(&mut self, archive_path: &Path, profile_id: &str, disc_id: &str) {
        let key = (
            archive_path.to_path_buf(),
            profile_id.to_owned(),
            disc_id.to_owned(),
        );
        if self.key.as_ref() != Some(&key) && self.worker.is_none() {
            let lookup = std::mem::take(&mut self.play_copy);
            let overrides = std::mem::take(&mut self.overrides);
            *self = Self::default();
            self.play_copy = lookup;
            self.overrides = overrides;
            self.key = Some(key);
        }
    }

    /// Drains the background job. Returns whether anything changed.
    pub(crate) fn poll(&mut self) -> bool {
        let Some(receiver) = self.worker.take() else {
            return false;
        };
        match receiver.try_recv() {
            Err(TryRecvError::Empty) => {
                self.worker = Some(receiver);
                false
            }
            Err(TryRecvError::Disconnected) => {
                self.error = Some("The texture pack worker stopped unexpectedly. Nothing is reported as installed; review History before retrying.".into());
                true
            }
            Ok(Work::Picked(path)) => {
                if let Some(path) = path {
                    self.source_root = Some(path);
                    self.plan = None;
                    self.transaction = None;
                    self.error = None;
                }
                true
            }
            Ok(Work::Inspected(Ok(plan))) => {
                self.plan = Some(*plan);
                true
            }
            Ok(Work::Inspected(Err(detail))) => {
                self.error = Some(detail);
                true
            }
            Ok(Work::Installed(Err(detail))) => {
                self.error = Some(format!("Install did not start: {detail}"));
                true
            }
            Ok(Work::Installed(Ok(result))) => {
                if result.apply.journal.status == SharedApplyStatus::Success {
                    self.error = None;
                    self.applied = Some(result.apply);
                } else {
                    self.error = Some(incomplete_install_message(&result));
                }
                true
            }
            Ok(Work::RolledBack(Err(detail))) => {
                self.error = Some(format!(
                    "Undo did not start: {detail}. The installed receipt was retained."
                ));
                true
            }
            Ok(Work::RolledBack(Ok(result))) => {
                self.finish_rollback(result);
                true
            }
        }
    }
}

pub(crate) fn show_ppsspp_texture_mod_panel(
    ui: &mut egui::Ui,
    state: &mut PpssppTextureModPageState,
    archive_path: &Path,
    profile: &PpssppProfile,
    same_copy: &play_copy::SameCopy,
    identity_report: Option<&GameIdentityReport>,
) {
    widgets::section_header(
        ui,
        "PPSSPP Texture Mods",
        Some("Choose a bounded texture pack, inspect the exact plan, then confirm installation."),
    );
    let Some(report) = identity_report else {
        widgets::card(ui, |ui| {
            ui.label("Load ROM Identity & Evidence first. Apply is disabled until PSP identity is verified.");
        });
        return;
    };
    let identity = match verified_ppsspp_texture_identity(report, archive_path) {
        Ok(v) => v,
        Err(e) => {
            state.reset();
            widgets::banner(
                ui,
                "Identity unavailable",
                &e.to_string(),
                widgets::StatusTone::Pending,
            );
            return;
        }
    };
    let destination = match ppsspp_texture_destination_root(profile) {
        Ok(v) => v,
        Err(e) => {
            widgets::banner(
                ui,
                "PPSSPP profile unavailable",
                &e.to_string(),
                widgets::StatusTone::Pending,
            );
            return;
        }
    };
    state.sync(archive_path, &profile.profile_id, &identity.disc_id);
    if !state.belongs_to(archive_path, &profile.profile_id, &identity.disc_id) {
        widgets::banner(
            ui,
            "Texture job still running",
            "A texture pack job for another game or profile is still running. Return to that game to see its result; nothing here can be changed until it finishes.",
            widgets::StatusTone::Pending,
        );
        return;
    }
    widgets::card(ui, |ui| {
        ui.label(format!("Verified Disc ID: {}", identity.disc_id));
        ui.label(format!("Destination root: {}", destination.display()));
        if let Some(source) = &state.source_root {
            ui.label(format!("Pack: {}", source.display()));
        }
        if widgets::action_button(
            ui,
            "Choose pack",
            widgets::ActionStyle::Primary,
            state.applied.is_none() && !state.is_busy(),
        )
        .clicked()
        {
            let (sender, receiver) = mpsc::channel();
            std::thread::spawn(move || {
                let _ = sender.send(Work::Picked(rfd::FileDialog::new().pick_folder()));
            });
            state.worker = Some(receiver);
        }
        if state.source_root.is_some()
            && state.plan.is_none()
            && !state.is_busy()
            && widgets::action_button(ui, "Inspect", widgets::ActionStyle::Secondary, true)
                .clicked()
        {
            let source = state.source_root.clone().expect("checked");
            let identity = identity.clone();
            let archive = archive_path.to_path_buf();
            let destination = destination.clone();
            let (sender, receiver) = mpsc::channel();
            // Reading the pack walks the filesystem: never on the window
            // thread.
            std::thread::spawn(move || {
                let _ = sender.send(Work::Inspected(
                    inspect_pack(source, identity, archive, destination).map(Box::new),
                ));
            });
            state.worker = Some(receiver);
        }
        if let Some(plan) = &state.plan {
            ui.label(format!(
                "Preview: {} entries; {} create, {} replace, {} already installed",
                plan.report.entries.len(),
                plan.report
                    .entries
                    .iter()
                    .filter(|e| matches!(
                        e.state,
                        archivefs_core::patch_manager::PreviewState::InstallNew
                    ))
                    .count(),
                plan.report
                    .entries
                    .iter()
                    .filter(|e| matches!(
                        e.state,
                        archivefs_core::patch_manager::PreviewState::ReplaceDifferent
                    ))
                    .count(),
                plan.report
                    .entries
                    .iter()
                    .filter(|e| matches!(
                        e.state,
                        archivefs_core::patch_manager::PreviewState::AlreadyInstalled
                    ))
                    .count()
            ));
            if state.transaction.is_none()
                && widgets::action_button(
                    ui,
                    "Confirm and install",
                    widgets::ActionStyle::Primary,
                    plan.is_applyable() && !state.is_busy(),
                )
                .clicked()
            {
                state.transaction = build_ppsspp_texture_pack_transaction_plan(
                    plan,
                    &profile.profile_id,
                    state.source_root.as_deref().expect("plan source"),
                )
                .ok();
            }
        }
        if let Some(plan) = state.transaction.take() {
            let (sender, receiver) = mpsc::channel();
            let overrides = state.overrides.clone();
            let planned = same_copy.clone();
            std::thread::spawn(move || {
                // Right before writing: Play must still use the PPSSPP this
                // plan was made for.
                let result = install_if_still_the_copy(
                    &plan,
                    &planned,
                    &play_copy::ppsspp_play_copy_now(&overrides),
                    || {
                        let history_root = default_shared_history_root().map_err(|e| e.detail)?;
                        let backup_root = default_shared_backup_root().map_err(|e| e.detail)?;
                        Ok((history_root, backup_root))
                    },
                );
                let _ = sender.send(Work::Installed(result));
            });
            state.worker = Some(receiver);
        }
        if state.is_busy() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Working… keep this page open until the result is shown.");
            });
        }
        if let Some(result) = &state.applied {
            show_applied_summary(ui, result);
            if let Some(path) = &result.journal_path
                && state.rollback_preview.is_none()
                && !state.is_busy()
            {
                match default_shared_backup_root() {
                    Ok(backups) => {
                        state.rollback_preview =
                            Some(preview_shared_rollback(path, &destination, &backups));
                    }
                    Err(error) => {
                        state.error = Some(format!("Undo is unavailable: {}", error.detail));
                    }
                }
            }
        }
        if let Some(preview) = state.rollback_preview.take() {
            if preview.available
                && widgets::action_button(
                    ui,
                    "Undo",
                    widgets::ActionStyle::Secondary,
                    !state.is_busy(),
                )
                .clicked()
            {
                let (sender, receiver) = mpsc::channel();
                std::thread::spawn(move || {
                    let result = (|| {
                        let history_root = default_shared_history_root().map_err(|e| e.detail)?;
                        let backup_root = default_shared_backup_root().map_err(|e| e.detail)?;
                        Ok(execute_shared_rollback(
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
                    let _ = sender.send(Work::RolledBack(result));
                });
                state.worker = Some(receiver);
            } else {
                state.rollback_preview = Some(preview);
            }
        }
        if let Some(error) = &state.error {
            widgets::banner(
                ui,
                "Texture pack unavailable",
                error,
                widgets::StatusTone::Warning,
            );
        }
    });
}

/// The install worker's body: writes nothing unless `now` is still the
/// copy `planned` the plan was made for. `roots` gives the history and
/// backup folders.
pub(crate) fn install_if_still_the_copy(
    plan: &archivefs_core::patch_manager::SharedTransactionPlan,
    planned: &play_copy::SameCopy,
    now: &PlayCopy<PpssppProfile>,
    roots: impl FnOnce() -> Result<(PathBuf, PathBuf), String>,
) -> Result<Box<PpssppTexturePackApplyResult>, String> {
    install_target_unchanged(planned, now)?;
    let (history_root, backup_root) = roots()?;
    Ok(Box::new(execute_ppsspp_texture_pack_apply(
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
    )))
}

/// Reads the pack and builds its plan (the Inspect button's work, run on a
/// worker).
pub(crate) fn inspect_pack(
    source: PathBuf,
    identity: PpssppTextureIdentity,
    archive: PathBuf,
    destination: PathBuf,
) -> Result<PpssppTexturePackPlan, String> {
    let build = build_ppsspp_texture_pack_manifest(&PpssppTexturePackBuildRequest {
        source_root: source.clone(),
        identity: identity.clone(),
        name: source
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("PPSSPP texture pack")
            .to_string(),
    })
    .map_err(|e| e.to_string())?;
    if !build.complete {
        return Err(format!(
            "Pack inspection rejected entries: {}",
            build
                .rejected
                .iter()
                .map(|v| v.reason.as_str())
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }
    build_ppsspp_texture_pack_preview(
        &archivefs_core::patch_manager::PpssppTexturePackPreviewRequest {
            selected_archive: archive,
            identity,
            destination_root: destination,
            source_root: source,
            manifest: build.manifest,
        },
    )
    .map_err(|e| e.to_string())
}

/// `Ok` only when the PPSSPP Play uses now has the settings folder the
/// install was planned for, started by the same program.
pub(crate) fn install_target_unchanged(
    planned: &play_copy::SameCopy,
    now: &PlayCopy<PpssppProfile>,
) -> Result<(), String> {
    play_copy::still_the_copy("PPSSPP", planned, now)
}

/// The PPSSPP texture-pack panel for the copy Play uses: the answer comes
/// from a worker with Play's own inputs (Setup's `overrides`, managed
/// AppImages, the saved choice). Until it arrives the panel says it is
/// checking; any answer but one copy is explained, and nothing is offered.
/// Returns whether "Open Emulator Setup" was pressed.
pub(crate) fn show_for_play_copy(
    ui: &mut egui::Ui,
    state: &mut PpssppTextureModPageState,
    archive_path: &Path,
    overrides: &EmulatorPathOverrides,
    identity_report: Option<&GameIdentityReport>,
) -> bool {
    state.overrides = overrides.clone();
    let find_with = overrides.clone();
    let answer = state.play_copy(Instant::now(), move || {
        play_copy::ppsspp_play_copy_now(&find_with)
    });
    if state.play_copy.is_running() {
        ui.ctx().request_repaint_after(Duration::from_millis(150));
    }
    match answer {
        None => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(CHECKING_PLAY_COPY);
            });
            false
        }
        Some(PlayCopy::Exact(profile, same_copy)) => {
            show_ppsspp_texture_mod_panel(
                ui,
                state,
                archive_path,
                &profile,
                &same_copy,
                identity_report,
            );
            false
        }
        Some(other) => play_copy::show_unanswered(ui, "PPSSPP", &other),
    }
}

fn incomplete_install_message(
    result: &archivefs_core::patch_manager::PpssppTexturePackApplyResult,
) -> String {
    let mut message = format!(
        "Install did not complete: {:?}",
        result.apply.journal.status
    );
    crate::shared_apply_warnings::append_lines(
        &mut message,
        crate::shared_apply_warnings::lines_after_rollback(&result.apply, result.rollback.as_ref()),
    );
    message
}

fn show_applied_summary(ui: &mut egui::Ui, result: &SharedApplyResult) {
    ui.label("Installed transactionally; provenance and rollback journal retained.");
    crate::shared_apply_warnings::show(ui, &crate::shared_apply_warnings::lines(result));
}

#[cfg(test)]
mod tests;
