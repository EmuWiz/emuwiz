//! Saves page: putting one PSP save folder back from a backup, with Undo.
//!
//! The work is Core's reviewed whole-folder restore
//! (`archivefs_core::save_library::psp_saves`): the folder there now is backed
//! up first, the backup is staged and verified outside the live folder, the
//! old folder is kept for Undo, and a restore that never finished is shown as
//! unfinished with the way back. Everything that reads or writes runs on the
//! worker; the page only shows what the worker answered.

use super::save_snapshots::SnapshotTarget;
use crate::ui::theme;
use archivefs_core::persistent_state_inventory::StateEmulator;
use archivefs_core::save_library::psp_saves;
use archivefs_core::save_snapshots::{
    EmulatorUseStatus, SaveArtifactType, SaveSnapshot, SaveSnapshotRequest,
    history::{create_snapshot_observed, default_closure_observer, nearest_existing_directory},
    tree_restore::{
        TreeRestoreJournal, TreeRestoreStatus,
        safety::{
            DirectoryRestorePreview, FilesystemSpace, QuiescenceProvider, RestoreSpaceProvider,
        },
    },
};
use eframe::egui;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Said before a PSP save folder is put back.
pub(super) const CONFIRM_TEXT: &str = "This replaces this game's PSP save folder with the backup. The save there now is backed up first, and Undo puts it back. Close PPSSPP (or RetroArch) before you confirm.";

/// Said when a restore of this folder never finished.
pub(super) const UNFINISHED_TEXT: &str = "A restore of this save did not finish. Your previous save is kept safely; this save is not shown as restored. Put the previous save back before playing.";

/// Whether this target is a PSP save folder this flow restores.
pub(super) fn applies(target: &SnapshotTarget) -> bool {
    target.location.artifact_type == SaveArtifactType::PspSavedata
        && matches!(
            target.emulator,
            StateEmulator::Ppsspp | StateEmulator::RetroArch
        )
}

#[derive(Clone, Debug, Default)]
pub(super) enum Flow {
    #[default]
    Idle,
    Confirm {
        snapshot: Box<SaveSnapshot>,
        target: Box<SnapshotTarget>,
        preview: Box<DirectoryRestorePreview>,
    },
}

#[derive(Default)]
pub(super) struct State {
    pub(super) job: Option<u64>,
    pub(super) flow: Flow,
    /// (save folder, success, message) for the last step.
    pub(super) feedback: Option<(PathBuf, bool, String)>,
    /// The newest restore of each PSP save folder, as the worker last read
    /// them. `None` until read; cleared when the saves are listed again.
    pub(super) journals: Option<BTreeMap<PathBuf, TreeRestoreJournal>>,
}

pub(super) enum Job {
    Journals {
        journal_root: PathBuf,
    },
    Preview {
        snapshot: Box<SaveSnapshot>,
        target: Box<SnapshotTarget>,
    },
    Apply {
        snapshot: Box<SaveSnapshot>,
        target: Box<SnapshotTarget>,
        preview: Box<DirectoryRestorePreview>,
        snapshot_root: PathBuf,
        journal_root: PathBuf,
    },
    /// Undo of a finished restore, or (`recover`) settling one that never
    /// finished by putting the previous save back.
    Undo {
        journal: Box<TreeRestoreJournal>,
        emulator: StateEmulator,
        journal_root: PathBuf,
        recover: bool,
    },
}

pub(super) enum Outcome {
    Journals(BTreeMap<PathBuf, TreeRestoreJournal>),
    Previewed {
        snapshot: Box<SaveSnapshot>,
        target: Box<SnapshotTarget>,
        result: Result<Box<DirectoryRestorePreview>, String>,
    },
    Finished {
        folder: PathBuf,
        ok: bool,
        message: String,
        journals: BTreeMap<PathBuf, TreeRestoreJournal>,
    },
}

/// Where restore journals are kept: beside the snapshot folder, in EmuWiz's
/// own data folder (the same place Core's `restore_journal_root` names).
pub(super) fn journal_root(snapshot_root: &Path) -> Option<PathBuf> {
    snapshot_root
        .parent()
        .map(|data| data.join("save-folder-restores"))
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// Backend worker entry point.
pub(super) fn run(job: Job) -> Outcome {
    run_with(job, &default_closure_observer())
}

pub(super) fn run_with(job: Job, observer: &dyn QuiescenceProvider) -> Outcome {
    match job {
        Job::Journals { journal_root } => {
            Outcome::Journals(psp_saves::folder_restore_journals(&journal_root))
        }
        Job::Preview { snapshot, target } => {
            let result = psp_saves::preview_folder_restore(&snapshot, observer)
                .map(Box::new)
                .map_err(|error| psp_saves::plain_refusal(&error));
            Outcome::Previewed {
                snapshot,
                target,
                result,
            }
        }
        Job::Apply {
            snapshot,
            target,
            preview,
            snapshot_root,
            journal_root,
        } => {
            let back_up_first = || back_up_current(&target, &snapshot_root, observer);
            let result = psp_saves::restore_folder(
                &snapshot,
                &preview,
                observer,
                &journal_root,
                &back_up_first,
                now(),
            );
            let (ok, message) = match result {
                Ok(_) => (
                    true,
                    "The save was put back. The save that was there is kept as a backup, and Undo puts it back."
                        .to_string(),
                ),
                Err(why) => (false, why),
            };
            Outcome::Finished {
                folder: target.location.path.clone(),
                ok,
                message,
                journals: psp_saves::folder_restore_journals(&journal_root),
            }
        }
        Job::Undo {
            journal,
            emulator,
            journal_root,
            recover,
        } => {
            let result = if recover {
                psp_saves::recover_folder_restore(&journal, emulator, observer, now())
            } else {
                psp_saves::undo_folder_restore(&journal, emulator, observer, now())
            };
            let (ok, message) = match result {
                Ok(done) if done.status == TreeRestoreStatus::RecoveryRequired => {
                    (false, UNFINISHED_TEXT.to_string())
                }
                Ok(_) if recover => (
                    true,
                    "The previous save was put back. Nothing else was changed.".to_string(),
                ),
                Ok(_) => (
                    true,
                    "Undone: the save you had before the restore is back.".to_string(),
                ),
                Err(error) => (false, psp_saves::plain_refusal(&error)),
            };
            Outcome::Finished {
                folder: journal.destination_root.clone(),
                ok,
                message,
                journals: psp_saves::folder_restore_journals(&journal_root),
            }
        }
    }
}

/// The reviewed snapshot of the folder there now, made only while the
/// emulator is proved closed and verified before the restore goes on.
fn back_up_current(
    target: &SnapshotTarget,
    snapshot_root: &Path,
    observer: &dyn QuiescenceProvider,
) -> Result<(), String> {
    let available_space_bytes = nearest_existing_directory(snapshot_root)
        .and_then(|dir| FilesystemSpace.available_bytes(&dir).ok());
    create_snapshot_observed(
        target.emulator,
        SaveSnapshotRequest {
            location: target.location.clone(),
            game_identity: Some(target.game_identity.clone()),
            platform: Some(target.platform.clone()),
            storage_root: snapshot_root.to_path_buf(),
            available_space_bytes,
            snapshot_id: None,
            now_unix_seconds: None,
            emulator_use: EmulatorUseStatus::Unknown,
        },
        observer,
    )
    .map(|_| ())
    .map_err(|error| error.to_string())
}

/// What the page does with a worker's answer. Returns the Activity message
/// and whether the step succeeded.
pub(super) fn receive(app: &mut super::App, id: u64, outcome: Outcome) -> (String, bool) {
    let state = &mut app.saves_states.psp_restore;
    if state.job == Some(id) {
        state.job = None;
    }
    match outcome {
        Outcome::Journals(journals) => {
            state.journals = Some(journals);
            ("Save restores checked. No files were changed.".into(), true)
        }
        Outcome::Previewed {
            snapshot,
            target,
            result,
        } => match result {
            Ok(preview) => {
                state.flow = Flow::Confirm {
                    snapshot,
                    target,
                    preview,
                };
                ("Restore previewed. No files were changed.".into(), true)
            }
            Err(why) => {
                state.flow = Flow::Idle;
                state.feedback = Some((target.location.path.clone(), false, why.clone()));
                (why, false)
            }
        },
        Outcome::Finished {
            folder,
            ok,
            message,
            journals,
        } => {
            state.flow = Flow::Idle;
            state.journals = Some(journals);
            state.feedback = Some((folder, ok, message.clone()));
            // The listing and snapshot history are read again.
            app.saves_states.snapshots.loaded_for = None;
            (message, ok)
        }
    }
}

pub(super) fn job_failed(app: &mut super::App, error: &str) {
    let state = &mut app.saves_states.psp_restore;
    state.job = None;
    let folder = match &state.flow {
        Flow::Confirm { target, .. } => Some(target.location.path.clone()),
        Flow::Idle => None,
    };
    state.flow = Flow::Idle;
    // What happened is read again rather than assumed.
    state.journals = None;
    if let Some(folder) = folder {
        state.feedback = Some((
            folder,
            false,
            format!("The step did not finish. Check this save before trying again. {error}"),
        ));
    }
}

/// Starts the preview of putting `snapshot` back.
pub(super) fn begin_preview(app: &mut super::App, snapshot: SaveSnapshot, target: SnapshotTarget) {
    app.saves_states.psp_restore.feedback = None;
    app.start_psp_folder_restore(
        "Previewing a save restore",
        Job::Preview {
            snapshot: Box::new(snapshot),
            target: Box::new(target),
        },
    );
}

/// The restore panel for one PSP save folder: an unfinished restore, Undo,
/// the confirmation and the last step's result.
pub(super) fn show(ui: &mut egui::Ui, app: &mut super::App, target: &SnapshotTarget) {
    let folder = target.location.path.clone();
    let Some(snapshot_root) = app.saves_states.snapshots.root.clone() else {
        return;
    };
    let Some(journal_root) = journal_root(&snapshot_root) else {
        return;
    };
    let busy = app.saves_states.psp_restore.job.is_some();
    if app.saves_states.psp_restore.journals.is_none() && !busy {
        app.start_psp_folder_restore(
            "Checking save restores",
            Job::Journals {
                journal_root: journal_root.clone(),
            },
        );
    }
    let journal = app
        .saves_states
        .psp_restore
        .journals
        .as_ref()
        .and_then(|journals| journals.get(&folder))
        .cloned();
    if let Some((path, ok, message)) = &app.saves_states.psp_restore.feedback
        && *path == folder
    {
        let color = if *ok {
            theme::success(ui)
        } else {
            theme::warning(ui)
        };
        ui.colored_label(color, message);
    }
    let flow = app.saves_states.psp_restore.flow.clone();
    if let Flow::Confirm {
        snapshot,
        target: confirm_target,
        preview,
    } = flow
        && confirm_target.location.path == folder
    {
        show_confirm(
            ui,
            app,
            snapshot,
            confirm_target,
            preview,
            snapshot_root,
            journal_root,
        );
        return;
    }
    let Some(journal) = journal else {
        return;
    };
    if psp_saves::unfinished(&journal) {
        ui.colored_label(theme::warning(ui), UNFINISHED_TEXT);
        if ui
            .add_enabled(!busy, egui::Button::new("Put back the previous save"))
            .on_hover_text("Finishes the interrupted restore by putting back exactly the save you had before it. Close the emulator first.")
            .clicked()
        {
            app.start_psp_folder_restore(
                "Putting back the previous save",
                Job::Undo {
                    journal: Box::new(journal),
                    emulator: target.emulator,
                    journal_root,
                    recover: true,
                },
            );
        }
    } else if journal.status == TreeRestoreStatus::Published
        && ui
            .add_enabled(!busy, egui::Button::new("Undo last restore"))
            .on_hover_text("Puts back the save you had before the last EmuWiz restore, if it has not changed since. Close the emulator first.")
            .clicked()
    {
        app.start_psp_folder_restore(
            "Undoing a save restore",
            Job::Undo {
                journal: Box::new(journal),
                emulator: target.emulator,
                journal_root,
                recover: false,
            },
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn show_confirm(
    ui: &mut egui::Ui,
    app: &mut super::App,
    snapshot: Box<SaveSnapshot>,
    target: Box<SnapshotTarget>,
    preview: Box<DirectoryRestorePreview>,
    snapshot_root: PathBuf,
    journal_root: PathBuf,
) {
    let busy = app.saves_states.psp_restore.job.is_some();
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.strong(format!(
            "Put back the save from {}?",
            super::save_snapshots::format_unix_seconds(preview.snapshot_unix_seconds)
        ));
        ui.label(CONFIRM_TEXT);
        let names = |paths: &[PathBuf]| {
            paths
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        };
        if !preview.files_to_replace.is_empty() {
            ui.label(format!("Replaced: {}", names(&preview.files_to_replace)));
        }
        if !preview.files_to_create.is_empty() {
            ui.label(format!("Brought back: {}", names(&preview.files_to_create)));
        }
        if !preview.files_to_remove.is_empty() {
            ui.colored_label(
                theme::warning(ui),
                format!(
                    "Not in the backup, so moved aside (kept for Undo): {}",
                    names(&preview.files_to_remove)
                ),
            );
        }
        let ready = preview.ready();
        if !ready {
            ui.colored_label(
                theme::warning(ui),
                psp_saves::plain_refusal(
                    &archivefs_core::save_snapshots::tree_restore::TreeRestoreError::Refused(
                        preview.refusals.clone(),
                    ),
                ),
            );
        }
        let mut confirm = false;
        let mut cancel = false;
        ui.horizontal_wrapped(|ui| {
            confirm = ui
                .add_enabled(ready && !busy, egui::Button::new("Put this save back"))
                .clicked();
            cancel = ui.add_enabled(!busy, egui::Button::new("Cancel")).clicked();
        });
        if cancel {
            app.saves_states.psp_restore.flow = Flow::Idle;
        } else if confirm {
            app.start_psp_folder_restore(
                "Restoring a save",
                Job::Apply {
                    snapshot,
                    target,
                    preview,
                    snapshot_root,
                    journal_root,
                },
            );
        }
    });
}
