//! Cemu Graphic Pack inspection, review, apply and undo panel.
//!
//! This is deliberately a thin GUI adapter over the core inspector and the
//! shared transaction journal. It never writes package contents or game media.

use std::path::{Path, PathBuf};

use archivefs_core::game_identity::GameIdentityReport;
use archivefs_core::patch_manager::{
    CemuGraphicPackInspection, CemuGraphicPackPlan, CemuProfile, SharedApplyConfirmation,
    SharedApplyOptions, SharedApplyResult, SharedApplyStatus, SharedRollbackConfirmation,
    SharedRollbackOptions, build_cemu_graphic_pack_plan, build_cemu_graphic_pack_transaction_plan,
    cemu_graphic_packs_root, default_shared_backup_root, default_shared_history_root,
    execute_shared_rollback, generate_shared_operation_id, inspect_cemu_graphic_pack,
    inspect_cemu_graphic_pack_zip, preview_cemu_graphic_pack_rollback, verified_cemu_title_id,
};
use eframe::egui;

use crate::emulator_setup::play_copy::{self, PlayCopy, PlayCopyLookup};
use crate::ui::components as widgets;

#[derive(Default)]
pub struct CemuGraphicPackPageState {
    archive: Option<PathBuf>,
    source: Option<PathBuf>,
    staging_root: Option<PathBuf>,
    inspection: Option<CemuGraphicPackInspection>,
    plan: Option<CemuGraphicPackPlan>,
    applied: Option<SharedApplyResult>,
    error: Option<String>,
    confirm_replace: bool,
    /// Which Cemu Play uses, found on a worker.
    play_copy: PlayCopyLookup<CemuProfile>,
    /// The copy (settings folder, program) the reviewed plan was made for.
    planned_copy: Option<play_copy::SameCopy>,
    /// "Open Emulator Setup" was pressed; the host takes it.
    open_setup: bool,
    /// The Install click's work on a worker: the check of which Cemu Play
    /// uses, then the install itself when it is still the reviewed copy.
    installing: Option<std::sync::mpsc::Receiver<Result<SharedApplyResult, String>>>,
}

impl Drop for CemuGraphicPackPageState {
    fn drop(&mut self) {
        if let Some(root) = &self.staging_root {
            let _ = std::fs::remove_dir_all(root);
        }
    }
}

impl CemuGraphicPackPageState {
    fn reset_for(&mut self, archive: &Path) {
        if self.archive.as_deref() == Some(archive) {
            return;
        }
        self.archive = Some(archive.to_path_buf());
        if let Some(root) = self.staging_root.take() {
            let _ = std::fs::remove_dir_all(root);
        }
        self.source = None;
        self.inspection = None;
        self.plan = None;
        self.applied = None;
        self.error = None;
        self.planned_copy = None;
        self.confirm_replace = false;
        // An install already running finishes on its worker with its own
        // journal; its answer belonged to the previous game's page.
        self.installing = None;
    }

    /// Whether "Open Emulator Setup" was pressed since the last call.
    pub(crate) fn take_open_setup(&mut self) -> bool {
        std::mem::take(&mut self.open_setup)
    }
}

pub fn show_cemu_graphic_pack_panel(
    ui: &mut egui::Ui,
    state: &mut CemuGraphicPackPageState,
    archive_path: &Path,
    identity: &GameIdentityReport,
) {
    if identity.platform != archivefs_core::game_identity::IdentityPlatform::WiiU {
        return;
    }
    state.reset_for(archive_path);
    finish_install(state);
    if state.installing.is_some() {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(150));
    }
    widgets::section_header(
        ui,
        "Cemu graphic pack",
        Some(
            "Inspect a Cemu graphic pack, review every file, install it into Cemu's graphicPacks folder, and undo it safely.",
        ),
    );
    widgets::card(ui, |ui| {
        ui.label("Choose a Cemu graphic-pack folder or ZIP. EmuWiz reads it without changing the package.");
        ui.horizontal_wrapped(|ui| {
            let pick_clicked = widgets::action_button(
                ui,
                "Inspect graphic-pack folder",
                widgets::ActionStyle::Secondary,
                true,
            )
            .clicked();
            if let Some(path) =
                crate::ui::picker::Dialog::new().pick_folder_if(ui.ctx(), pick_clicked)
            {
                inspect_selected(state, path);
            }
            let pick_clicked = widgets::action_button(
                ui,
                "Inspect graphic-pack ZIP",
                widgets::ActionStyle::Secondary,
                true,
            )
            .clicked();
            if let Some(path) =
                crate::ui::picker::Dialog::new().pick_file_if(ui.ctx(), pick_clicked)
            {
                inspect_selected(state, path);
            }
        });
        if let Some(error) = &state.error {
            widgets::banner(
                ui,
                "Graphic pack needs review",
                error,
                widgets::StatusTone::Blocked,
            );
        }
    });
    let Some(inspection) = state.inspection.clone() else {
        return;
    };
    let Some(title_id) = verified_cemu_title_id(identity, archive_path) else {
        widgets::banner(
            ui,
            "Target game could not be confirmed",
            "The selected Wii U title has no safe structural title-ID evidence. EmuWiz will not guess from a filename or pack name.",
            widgets::StatusTone::Warning,
        );
        return;
    };
    // The Cemu Play uses (its binding and the saved choice), found on a
    // worker; never simply the first copy found.
    let answer = state
        .play_copy
        .answer(std::time::Instant::now(), play_copy::cemu_play_copy_now);
    if state.play_copy.is_running() {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(150));
    }
    let profile = match answer {
        None => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Checking which Cemu Play uses…");
            });
            return;
        }
        Some(PlayCopy::Exact(profile, same_copy)) => (profile, same_copy),
        Some(other) => {
            if play_copy::show_unanswered(ui, "Cemu", &other) {
                state.open_setup = true;
            }
            return;
        }
    };
    let (profile, same_copy) = (&profile.0, &profile.1);
    if state
        .planned_copy
        .as_ref()
        .is_some_and(|planned| planned != same_copy)
    {
        // The copy changed under a reviewed plan: review again.
        state.plan = None;
        state.planned_copy = None;
    }
    let Ok(destination_root) = cemu_graphic_packs_root(profile) else {
        return;
    };
    widgets::card(ui, |ui| {
        ui.strong(format!("Pack: {}", inspection.pack_name));
        ui.label(format!(
            "Target title ID(s): {}",
            inspection.title_ids.join(", ")
        ));
        ui.label(format!("Selected game title ID: {title_id}"));
        ui.label(format!(
            "Files: {} · expanded size: {} bytes",
            inspection.files.len(),
            inspection.total_bytes
        ));
        ui.label(format!(
            "Destination: {}",
            destination_root.join(&inspection.pack_name).display()
        ));
        if state.plan.is_none()
            && widgets::action_button(
                ui,
                "Review exact changes",
                widgets::ActionStyle::Primary,
                true,
            )
            .clicked()
        {
            match build_cemu_graphic_pack_plan(
                &inspection,
                &title_id,
                archive_path,
                &destination_root,
            )
            .and_then(|plan| {
                build_cemu_graphic_pack_transaction_plan(&plan, &profile.profile_id).map(|_| plan)
            }) {
                Ok(plan) => {
                    state.plan = Some(plan);
                    state.planned_copy = Some(same_copy.clone());
                    state.error = None;
                }
                Err(error) => state.error = Some(error.to_string()),
            }
        }
    });
    if let Some(plan) = state.plan.clone() {
        show_plan(ui, state, &plan, &profile.profile_id);
    }
    if let Some(applied) = state.applied.as_ref() {
        widgets::card(ui, |ui| {
            show_apply_summary(ui, applied);
            if applied.journal.status == SharedApplyStatus::Success
                && widgets::action_button(
                    ui,
                    "Undo this install",
                    widgets::ActionStyle::Secondary,
                    true,
                )
                .clicked()
            {
                let Some(journal_path) = applied.journal_path.as_ref() else {
                    return;
                };
                let Ok(history_root) = default_shared_history_root() else {
                    return;
                };
                let Ok(backup_root) = default_shared_backup_root() else {
                    return;
                };
                let preview = preview_cemu_graphic_pack_rollback(
                    journal_path,
                    &applied
                        .journal
                        .destination_root
                        .to_path_buf()
                        .unwrap_or_default(),
                    &backup_root,
                );
                let result = execute_shared_rollback(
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
                );
                if result.status == SharedApplyStatus::Success {
                    ui.label("Undo completed; unrelated Cemu files were preserved.");
                } else {
                    ui.label("Undo was blocked because the destination changed.");
                }
            }
        });
    }
}

fn inspect_selected(state: &mut CemuGraphicPackPageState, path: PathBuf) {
    state.source = Some(path.clone());
    state.plan = None;
    state.applied = None;
    state.error = None;
    if path.is_dir() {
        match inspect_cemu_graphic_pack(&path) {
            Ok(inspection) => state.inspection = Some(inspection),
            Err(error) => state.error = Some(error.to_string()),
        }
    } else {
        match inspect_cemu_graphic_pack_zip(&path) {
            Ok(preview) => {
                state.staging_root = Some(preview.staging_root);
                state.inspection = Some(preview.inspection);
            }
            Err(error) => state.error = Some(error.to_string()),
        }
    }
}

fn show_apply_summary(ui: &mut egui::Ui, applied: &SharedApplyResult) {
    let label = match applied.journal.status {
        SharedApplyStatus::Success => "Installed successfully",
        SharedApplyStatus::PartialFailure => "Install partially failed",
        _ => "Install failed",
    };
    ui.strong(label);
    if let Some(path) = &applied.journal_path {
        ui.label(format!("Receipt: {}", path.display()));
    }
    crate::shared_apply_warnings::show(ui, &crate::shared_apply_warnings::lines(applied));
}

fn show_plan(
    ui: &mut egui::Ui,
    state: &mut CemuGraphicPackPageState,
    plan: &CemuGraphicPackPlan,
    profile_id: &str,
) {
    widgets::card(ui, |ui| {
        ui.strong("Exact changes");
        for entry in &plan.report.entries {
            let action = match entry.proposed_action {
                archivefs_core::patch_manager::PreviewProposedAction::Install => "Create",
                archivefs_core::patch_manager::PreviewProposedAction::Replace => "Replace",
                archivefs_core::patch_manager::PreviewProposedAction::Skip => "Already installed",
                archivefs_core::patch_manager::PreviewProposedAction::Blocked => "Blocked",
            };
            ui.label(format!(
                "{action}: {}",
                entry
                    .destination_path
                    .as_deref()
                    .unwrap_or(Path::new("(blocked)"))
                    .display()
            ));
        }
        ui.label(format!(
            "Install: {} · replace: {} · already installed: {} · blocked: {}",
            plan.report.summary.install_new,
            plan.report.summary.replace_different,
            plan.report.summary.already_installed,
            plan.report.summary.blocked
        ));
        if state.installing.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Checking which Cemu Play uses…");
            });
        } else if plan.report.complete && plan.report.summary.blocked == 0 {
            if widgets::action_button(
                ui,
                "Install reviewed pack",
                widgets::ActionStyle::Primary,
                true,
            )
            .clicked()
            {
                // Right before writing: Play must still use the Cemu this
                // plan was reviewed for. Checked and installed on a worker.
                let planned = state.planned_copy.clone();
                let plan = plan.clone();
                let profile_id = profile_id.to_string();
                let (sender, receiver) = std::sync::mpsc::channel();
                crate::gui_v2::backend::spawn_worker(move || {
                    let now = play_copy::cemu_play_copy_now();
                    let Some(planned) = planned else {
                        let _ = sender.send(Err(play_copy::changed_sentence("Cemu")));
                        return;
                    };
                    let result = install_after_check(&planned, &now, || {
                        build_cemu_graphic_pack_transaction_plan(&plan, &profile_id)
                            .map_err(|error| error.to_string())
                            .and_then(apply_transaction)
                            .map(|result| result.apply)
                    });
                    let _ = sender.send(result);
                });
                state.installing = Some(receiver);
            }
        } else {
            ui.label("Install is blocked until every file and target is safe and unambiguous.");
        }
    });
}

/// Takes the Install worker's answer once it has one.
fn finish_install(state: &mut CemuGraphicPackPageState) {
    use std::sync::mpsc::TryRecvError;
    let Some(receiver) = &state.installing else {
        return;
    };
    let result = match receiver.try_recv() {
        Ok(result) => result,
        Err(TryRecvError::Empty) => return,
        Err(TryRecvError::Disconnected) => {
            Err("The install stopped before it finished. Look again.".to_string())
        }
    };
    state.installing = None;
    match result {
        Ok(applied) => {
            state.applied = Some(applied);
            state.plan = None;
        }
        Err(error) => state.error = Some(error),
    }
}

/// `install` runs only when the Cemu Play uses `now` has the settings
/// folder the plan was reviewed for; otherwise nothing is written.
pub(crate) fn install_after_check<R>(
    planned: &play_copy::SameCopy,
    now: &PlayCopy<CemuProfile>,
    install: impl FnOnce() -> Result<R, String>,
) -> Result<R, String> {
    install_target_unchanged(planned, now)?;
    install()
}

/// `Ok` only when the Cemu Play uses now has the settings folder the plan
/// was reviewed for.
pub(crate) fn install_target_unchanged(
    planned: &play_copy::SameCopy,
    now: &PlayCopy<CemuProfile>,
) -> Result<(), String> {
    play_copy::still_the_copy("Cemu", planned, now)
}

fn apply_transaction(
    plan: archivefs_core::patch_manager::SharedTransactionPlan,
) -> Result<archivefs_core::patch_manager::CemuGraphicPackApplyResult, String> {
    let history_root = default_shared_history_root().map_err(|e| e.detail)?;
    let backup_root = default_shared_backup_root().map_err(|e| e.detail)?;
    Ok(archivefs_core::patch_manager::apply_cemu_graphic_pack(
        &plan,
        &SharedApplyOptions {
            dry_run: false,
            confirmation: Some(SharedApplyConfirmation {
                plan_id: plan.plan_id.clone(),
                general_approved: true,
                replacement_approved: true,
            }),
            operation_id: generate_shared_operation_id(),
            timestamp_unix_seconds: now(),
            current_context: plan.context.clone(),
            history_root,
            backup_root,
        },
    ))
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_result_shows_shared_transaction_warnings() {
        use crate::shared_apply_warnings::test_support::{
            assert_shows_warning, render, warned_result,
        };
        let result = warned_result();
        assert_shows_warning(&render(|ui| show_apply_summary(ui, &result)));
    }
}
