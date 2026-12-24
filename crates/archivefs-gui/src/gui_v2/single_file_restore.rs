//! Restore and Undo for one single-file save: RetroArch SRAM, or a save
//! state. A state's compatibility is one of three levels
//! (`save_library::state_origin`): Verified goes back like any save; Unknown
//! goes back only through an explicit Try restore, with its warning; an
//! Incompatible state is kept and the reason shown. Each restore makes a
//! verified backup first and can be undone.
//!
//! Journey: pick a verified snapshot -> Preview (identity, freshness, exactly
//! what changes, emulator closure) -> explicit Confirm -> guarded restore ->
//! Undo. Every write goes through `archivefs_core::save_snapshots` (backup,
//! journal-before-publish, atomic rename, post-write verification) under
//! `single_file_guard`, which re-proves the emulator is closed at the moment
//! of the write. This module never writes a save itself. Only SRAM files with
//! verified cartridge association reach it; cards, directories and savestates
//! keep their own routes or stay inspection-only.

use super::save_snapshots::{SnapshotTarget, format_unix_seconds};
use archivefs_core::save_library::state_origin;
use archivefs_core::save_snapshots::{
    NewerProgressKeep, SaveArtifactType, SaveQuiescenceRequirement, SaveRestoreApplyOptions,
    SaveRestorePreflight, SaveRestoreReceipt, SaveSnapshot, SaveTargetBinding, StateCompatibility,
    StateRestoreGate, build_single_file_restore_preflight, build_state_restore_preflight,
    history::restore_quiescence,
    list_single_file_restore_receipts,
    single_file_guard::{
        restore_single_file_guarded, restore_state_guarded, undo_single_file_guarded,
        undo_single_file_keeping_newer_guarded,
    },
    tree_restore::safety::QuiescenceProvider,
    verify_snapshot,
};
use eframe::egui;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

/// Why a target may be restored here at all. A state is offered, and its
/// preview says whether this one may go back and why not.
pub(super) fn restorable(target: &SnapshotTarget) -> bool {
    use archivefs_core::persistent_state_inventory::StateEmulator;
    // The save kinds the core guard restores (save_snapshots: RetroArch SRAM
    // and states, Snes9x SRAM and state slots, FS-UAE states).
    match target.location.artifact_type {
        SaveArtifactType::Sram => true,
        SaveArtifactType::SaveState => {
            matches!(
                target.emulator,
                StateEmulator::RetroArch | StateEmulator::FsUae
            ) || snes9x_state(target)
        }
        _ => false,
    }
}

/// For a save state: its gate now, from what EmuWiz recorded about it and
/// the emulator and core installed now. `None` for other saves.
fn state_gate(
    snapshot: &SaveSnapshot,
    records: &Path,
    try_unknown: bool,
) -> Option<StateRestoreGate> {
    (snapshot.manifest.artifact_type == SaveArtifactType::SaveState)
        .then(|| state_origin::gate_now(records, snapshot, try_unknown))
}

/// A Snes9x state slot: restorable, but its compatibility is Unknown.
fn snes9x_state(target: &SnapshotTarget) -> bool {
    target.location.artifact_type == SaveArtifactType::SaveState
        && target.emulator == archivefs_core::persistent_state_inventory::StateEmulator::Snes9x
}

/// Said at the confirm before a save state is restored.
pub(super) const STATE_COMPATIBILITY_UNKNOWN: &str = "Compatibility unknown: this is a Snes9x save state for this game and slot. EmuWiz cannot prove your Snes9x version loads it. If it does not, use Undo.";

#[derive(Clone, Debug)]
pub(super) struct Dirs {
    pub(super) backup_root: PathBuf,
    pub(super) receipt_root: PathBuf,
    /// Where EmuWiz records which emulator build made a save state.
    pub(super) record_root: PathBuf,
}

/// Everything the confirmation shows, captured at preview time.
#[derive(Clone, Debug)]
pub(super) struct Preview {
    pub(super) snapshot: SaveSnapshot,
    pub(super) target: SnapshotTarget,
    pub(super) preflight: SaveRestorePreflight,
    pub(super) snapshot_bytes: u64,
    pub(super) current_bytes: Option<u64>,
    pub(super) current_modified: Option<u64>,
    pub(super) current_newer: bool,
    pub(super) identical: bool,
    /// A save state's compatibility at preview time; `None` for other saves.
    pub(super) state: Option<StateCompatibility>,
    /// Restoring into a working copy: the original save the game uses,
    /// which this restore does not touch.
    pub(super) working_copy_of: Option<PathBuf>,
}

#[derive(Clone, Debug, Default)]
pub(super) enum Flow {
    #[default]
    Idle,
    Confirm(Box<Preview>),
    /// The save was played since the restore: Undo would replace that newer
    /// progress, so it is explained and asked for by name first.
    ConfirmNewer {
        receipt: Box<SaveRestoreReceipt>,
        target: Box<SnapshotTarget>,
    },
    Done {
        receipt: Box<SaveRestoreReceipt>,
        target: Box<SnapshotTarget>,
        opened_during: bool,
        undone: bool,
    },
}

impl Flow {
    fn path(&self) -> Option<&Path> {
        match self {
            Self::Idle => None,
            Self::Confirm(preview) => Some(&preview.target.location.path),
            Self::ConfirmNewer { target, .. } => Some(&target.location.path),
            Self::Done { target, .. } => Some(&target.location.path),
        }
    }
}

#[derive(Default)]
pub(super) struct State {
    pub(super) dirs: Option<Dirs>,
    dirs_resolved: bool,
    pub(super) job: Option<u64>,
    /// The page (game, inventory generation) shown when `job` started.
    pub(super) started_for: Option<(i64, u64)>,
    pub(super) flow: Flow,
    /// The person ticked "replace it anyway" for a restore whose current file
    /// is not proved to be this game's save.
    pub(super) owner_ack: bool,
    /// (save path, success, message) for the last action.
    pub(super) feedback: Option<(PathBuf, bool, String)>,
    /// (save path, damaged restore record, confirming) after an Undo was
    /// refused for that record: offered to be set aside.
    pub(super) damaged: Option<(PathBuf, PathBuf, bool)>,
    /// Multi-disc carry-overs that can still be undone, and when they were
    /// last read (see [`show_carried`]).
    carried: Vec<SaveRestoreReceipt>,
    carried_read: Option<std::time::Instant>,
}

impl State {
    #[cfg(test)]
    pub(super) fn dirs_for_tests(&mut self, dirs: Option<Dirs>) {
        self.dirs = dirs;
        self.dirs_resolved = true;
    }

    pub(super) fn dirs(&mut self) -> Option<Dirs> {
        if !self.dirs_resolved {
            self.dirs_resolved = true;
            #[cfg(not(test))]
            {
                self.dirs = archivefs_core::save_snapshots::default_single_file_restore_roots()
                    .ok()
                    .zip(state_origin::default_record_root().ok())
                    .map(|((backup_root, receipt_root), record_root)| Dirs {
                        backup_root,
                        receipt_root,
                        record_root,
                    });
            }
        }
        self.dirs.clone()
    }
}

#[derive(Clone)]
pub(super) enum Job {
    Prepare {
        snapshot: Box<SaveSnapshot>,
        target: Box<SnapshotTarget>,
        /// Where save-state records are kept (see [`Dirs::record_root`]).
        records: PathBuf,
        /// Restoring into EmuWiz's working copy of the snapshot's save
        /// (`target` is then at the copy). `None` for the save itself.
        working_copy: Option<Box<archivefs_core::save_storage_guard::WorkingCopy>>,
    },
    Apply {
        preview: Box<Preview>,
        dirs: Dirs,
    },
    Undo {
        receipt: Box<SaveRestoreReceipt>,
        target: Box<SnapshotTarget>,
    },
    /// Undo of a restore whose save was played since: the newer progress is
    /// kept (verified) first. Only started from [`Flow::ConfirmNewer`].
    UndoKeepingNewer {
        receipt: Box<SaveRestoreReceipt>,
        target: Box<SnapshotTarget>,
        dirs: Dirs,
    },
    /// A step pressed on a game page: before anything is read or written,
    /// the worker reads that game's backups afresh from the page's own game
    /// (`shown`, never from the list the button was in) and goes on only if
    /// exactly this backup or this restore is among them.
    Checked {
        shown: Option<Box<ShownGame>>,
        job: Box<Job>,
    },
}

/// The game a game page showed when Restore or Undo was pressed: its save
/// places and catalogue content as the page built them (the same input as
/// its history read), not the listed backups.
#[derive(Clone, Debug)]
pub(super) struct ShownGame {
    pub(super) root: PathBuf,
    pub(super) targets: Vec<SnapshotTarget>,
    pub(super) game_content: Option<archivefs_core::save_library::pre_cheat::CataloguedGame>,
    /// Where this page's restore receipts and their backups are kept.
    pub(super) dirs: Option<Dirs>,
}

/// `job` bound to the game page shown now (see [`Job::Checked`]).
pub(super) fn for_shown_game(app: &super::App, job: Job) -> Job {
    Job::Checked {
        shown: app.saves_states.snapshots.shown.clone().map(Box::new),
        job: Box::new(job),
    }
}

/// Worker: whether `job`'s backup or restore belongs to `shown`, read afresh.
fn belongs_to_shown_game(
    shown: Option<&ShownGame>,
    job: &Job,
    observer: &dyn QuiescenceProvider,
) -> Result<(), String> {
    let Some(shown) = shown else {
        return Err("The game shown could not be told, so nothing was restored or undone. Open the game again and retry. Nothing was changed.".into());
    };
    let report = super::save_snapshots::history_report_in(
        &shown.root,
        &shown.targets,
        shown.game_content.as_ref(),
        observer,
        shown
            .dirs
            .as_ref()
            .map(|dirs| (dirs.receipt_root.as_path(), dirs.backup_root.as_path())),
    );
    // Listed under exactly the save it is to be written to (a backup of
    // another save of the same game is not enough).
    let snapshot_listed = |snapshot: &SaveSnapshot, save: &Path| {
        report.records.get(save).is_some_and(|record| {
            record
                .entries
                .iter()
                .any(|entry| entry.snapshot == *snapshot)
        }) || report
            .pre_cheat
            .iter()
            .any(|(backup, _)| backup == snapshot)
    };
    // A working copy restored into must be one of this game's own working
    // copies, of the save the backup was taken from.
    let copy_listed = |original: &Path, copy: &Path| {
        report.records.values().any(|record| {
            record
                .working_copies
                .iter()
                .any(|entry| entry.copy.original == original && entry.copy.copy == copy)
        })
    };
    // A multi-disc carry-over: onto one of this game's own save places, and
    // still among the carry-overs read afresh.
    let carried_listed = |receipt: &SaveRestoreReceipt| {
        let path = &receipt.target_binding.target_path;
        shown
            .targets
            .iter()
            .any(|target| &target.location.path == path)
            && shown.dirs.as_ref().is_some_and(|dirs| {
                carried_receipts(&dirs.receipt_root, &dirs.backup_root)
                    .iter()
                    .any(|listed| listed.transaction_id == receipt.transaction_id)
            })
    };
    let receipt_listed = |receipt: &SaveRestoreReceipt| {
        let same = |listed: &SaveRestoreReceipt| listed.transaction_id == receipt.transaction_id;
        report.records.values().any(|record| {
            record.undoable.as_deref().is_some_and(same)
                || record.played_since.as_deref().is_some_and(same)
                || record
                    .working_copies
                    .iter()
                    .any(|copy| copy.undoable.as_deref().is_some_and(same))
        }) || report.pre_cheat_undo.values().any(|listed| same(listed))
    };
    let listed = match job {
        Job::Prepare {
            snapshot,
            target,
            working_copy,
            ..
        } => {
            let save = working_copy
                .as_deref()
                .map_or(target.location.path.as_path(), |copy| {
                    copy.original.as_path()
                });
            snapshot_listed(snapshot, save)
                && working_copy
                    .as_deref()
                    .is_none_or(|copy| copy_listed(&copy.original, &copy.copy))
        }
        // The preview put the working copy's path into the backup's
        // manifest; the backup is listed under the save it was taken from.
        Job::Apply { preview, .. } => match &preview.working_copy_of {
            Some(original) => {
                let mut snapshot = preview.snapshot.clone();
                snapshot.manifest.original_save_path = original.clone();
                snapshot_listed(&snapshot, original)
                    && copy_listed(original, &preview.target.location.path)
            }
            None => snapshot_listed(&preview.snapshot, &preview.target.location.path),
        },
        Job::Undo { receipt, .. } => receipt_listed(receipt) || carried_listed(receipt),
        Job::UndoKeepingNewer { receipt, .. } => receipt_listed(receipt),
        Job::Checked { .. } => false,
    };
    if listed {
        return Ok(());
    }
    // Not listed because its place could not be read now: say that.
    let place = match job {
        Job::Prepare { target, .. }
        | Job::Undo { target, .. }
        | Job::UndoKeepingNewer { target, .. } => Some(target.location.path.clone()),
        Job::Apply { preview, .. } => Some(
            preview
                .working_copy_of
                .clone()
                .unwrap_or_else(|| preview.target.location.path.clone()),
        ),
        Job::Checked { .. } => None,
    };
    let unreadable = report.unreadable.clone().or_else(|| {
        place
            .as_ref()
            .and_then(|place| report.unreadable_saves.get(place).cloned())
    });
    Err(match unreadable {
        Some(why) => format!(
            "This game's saves could not be read just now ({why}), so nothing was restored or undone. Nothing was changed."
        ),
        None => "This backup does not belong to the game shown, so nothing was restored or undone. Nothing was changed.".into(),
    })
}

/// The refusal for `job` without running it.
fn refused(job: Job, why: String) -> Outcome {
    match job {
        Job::Prepare { .. } | Job::Checked { .. } => Outcome::Prepared(Err(why)),
        Job::Apply { preview, .. } => Outcome::Applied {
            target: Box::new(preview.target.clone()),
            result: Err(why),
            working_copy_of: preview.working_copy_of.clone(),
        },
        Job::Undo { receipt, target } => Outcome::Undone {
            receipt,
            target,
            result: Err(why),
            damaged: None,
        },
        Job::UndoKeepingNewer {
            receipt, target, ..
        } => Outcome::UndoneKeepingNewer {
            receipt,
            target,
            result: Err(why),
            damaged: None,
        },
    }
}

pub(super) enum Outcome {
    Prepared(Result<Box<Preview>, String>),
    Applied {
        target: Box<SnapshotTarget>,
        result: Result<(Box<SaveRestoreReceipt>, bool), String>,
        /// The restore went into a working copy of this original save.
        working_copy_of: Option<PathBuf>,
    },
    Undone {
        receipt: Box<SaveRestoreReceipt>,
        target: Box<SnapshotTarget>,
        result: Result<bool, String>,
        /// Refused because of this damaged restore record (owner
        /// 2026-12-24): the page names it and offers to set it aside.
        damaged: Option<PathBuf>,
    },
    /// (a program may have opened the save meanwhile, where the newer
    /// progress was kept)
    UndoneKeepingNewer {
        receipt: Box<SaveRestoreReceipt>,
        target: Box<SnapshotTarget>,
        result: Result<(bool, Option<PathBuf>), String>,
        damaged: Option<PathBuf>,
    },
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// Backend worker entry point.
pub(super) fn run(job: Job) -> Outcome {
    run_with(
        job,
        &archivefs_core::save_snapshots::history::default_closure_observer(),
    )
}

pub(super) fn run_with(job: Job, observer: &dyn QuiescenceProvider) -> Outcome {
    // A write first looks afresh, with a time limit, at the save's drive:
    // one that does not answer is refused, never waited on (owner
    // 2026-12-24).
    // The backup's own drive too, where the job keeps one.
    let writes_to: Vec<PathBuf> = match &job {
        Job::Apply { preview, dirs } => vec![
            preview.target.location.path.clone(),
            dirs.backup_root.clone(),
        ],
        Job::UndoKeepingNewer { target, dirs, .. } => {
            vec![target.location.path.clone(), dirs.backup_root.clone()]
        }
        Job::Undo { target, .. } => vec![target.location.path.clone()],
        Job::Prepare { .. } | Job::Checked { .. } => Vec::new(),
    };
    if let Some(why) = writes_to
        .iter()
        .find_map(|path| archivefs_core::bounded_paths::refuse_unless_answering(path).err())
    {
        return refused(job, why);
    }
    match job {
        Job::Checked { shown, job } => {
            match belongs_to_shown_game(shown.as_deref(), &job, observer) {
                Ok(()) => run_with(*job, observer),
                Err(why) => refused(*job, why),
            }
        }
        Job::Prepare {
            snapshot,
            target,
            records,
            working_copy,
        } => Outcome::Prepared(prepare(
            *snapshot,
            *target,
            &records,
            working_copy.as_deref(),
            observer,
        )),
        Job::Apply { preview, dirs } => {
            let target = Box::new(preview.target.clone());
            Outcome::Applied {
                target,
                result: apply(&preview, &dirs, observer),
                working_copy_of: preview.working_copy_of.clone(),
            }
        }
        Job::Undo { receipt, target } => {
            let (result, damaged) = match undo_is_for_this_save(&receipt, &target) {
                Ok(()) => undo(&receipt, &target, observer),
                Err(why) => (Err(why), None),
            };
            Outcome::Undone {
                receipt,
                target,
                result,
                damaged,
            }
        }
        Job::UndoKeepingNewer {
            receipt,
            target,
            dirs,
        } => {
            let (result, damaged) = match undo_is_for_this_save(&receipt, &target) {
                Ok(()) => undo_keeping_newer(&receipt, &target, &dirs, observer),
                Err(why) => (Err(why), None),
            };
            Outcome::UndoneKeepingNewer {
                receipt,
                target,
                result,
                damaged,
            }
        }
    }
}

fn prepare(
    mut snapshot: SaveSnapshot,
    target: SnapshotTarget,
    records: &Path,
    working_copy: Option<&archivefs_core::save_storage_guard::WorkingCopy>,
    observer: &dyn QuiescenceProvider,
) -> Result<Box<Preview>, String> {
    if !restorable(&target) {
        return Err("This kind of save cannot be restored from here.".into());
    }
    verify_snapshot(&snapshot).map_err(|error| {
        format!("This snapshot no longer matches its checksums, so it will not be used. ({error})")
    })?;
    if let Some(copy) = working_copy {
        // A backup of the save goes into EmuWiz's own working copy of that
        // same save, and only there: never the original, never another file.
        if copy.original != snapshot.manifest.original_save_path
            || copy.copy != target.location.path
        {
            return Err(
                "This backup is not of the save this working copy was made from, so it will not be used."
                    .into(),
            );
        }
        snapshot.manifest.original_save_path = copy.copy.clone();
    }
    let manifest = &snapshot.manifest;
    if manifest.original_save_path != target.location.path
        || manifest.game_identity != super::save_snapshots::recorded_identity(&target)
    {
        return Err(
            "This snapshot is not recorded for this game's save, so it will not be used.".into(),
        );
    }
    let binding = SaveTargetBinding::from_snapshot(&snapshot);
    let quiescence = restore_quiescence(target.emulator, &target.location.path, observer);
    // An unknown state is previewed as Try restore would do it; the preview
    // shows the warning and asks for Try restore by name.
    let gate = state_gate(&snapshot, records, true);
    let preflight = match &gate {
        None => build_single_file_restore_preflight(&snapshot, &binding, quiescence),
        Some(gate) => build_state_restore_preflight(&snapshot, &binding, quiescence, gate),
    };
    let state = gate.map(|gate| gate.compatibility);
    let snapshot_bytes = manifest
        .artifacts
        .first()
        .map_or(0, |artifact| artifact.size_bytes);
    let snapshot_modified = manifest
        .artifacts
        .first()
        .and_then(|a| a.modified_unix_seconds);
    let metadata = fs::symlink_metadata(&target.location.path).ok();
    let current_modified = metadata
        .as_ref()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs());
    Ok(Box::new(Preview {
        state,
        identical: preflight.target_fingerprint.as_deref()
            == Some(preflight.snapshot_sha256.as_str()),
        current_bytes: metadata.as_ref().filter(|m| m.is_file()).map(|m| m.len()),
        current_newer: current_modified
            .zip(snapshot_modified)
            .is_some_and(|(current, snap)| current > snap),
        current_modified,
        snapshot_bytes,
        snapshot,
        target,
        preflight,
        working_copy_of: working_copy.map(|copy| copy.original.clone()),
    }))
}

fn apply(
    preview: &Preview,
    dirs: &Dirs,
    observer: &dyn QuiescenceProvider,
) -> Result<(Box<SaveRestoreReceipt>, bool), String> {
    if !preview.preflight.ready() || preview.identical {
        return Err("This restore was not confirmable. Nothing was changed.".into());
    }
    let options = SaveRestoreApplyOptions {
        backup_root: dirs.backup_root.clone(),
        receipt_root: dirs.receipt_root.clone(),
        now_unix_seconds: now(),
    };
    // A state's compatibility is decided again now, not taken from the
    // preview. Try restore covers only a state that was Unknown when the
    // person chose it.
    let tried = matches!(preview.state, Some(StateCompatibility::Unknown(_)));
    match state_gate(&preview.snapshot, &dirs.record_root, tried) {
        None => restore_single_file_guarded(
            &preview.snapshot,
            &preview.preflight,
            preview.target.emulator,
            observer,
            &options,
        ),
        Some(gate) => restore_state_guarded(
            &preview.snapshot,
            &preview.preflight,
            &gate,
            preview.target.emulator,
            observer,
            &options,
        ),
    }
    .map(|done| (Box::new(done.result.receipt), done.opened_during_restore))
    .map_err(|error| {
        refused_on_unwatchable(&error, &preview.target.location.path)
            .unwrap_or_else(|| format!("The save was not restored. {}", explain(&error)))
    })
}

/// Worker, directly before an Undo writes (stale Undo, owner 2026-12-24):
/// the restore being undone must be one of exactly this save: the same file,
/// the same kind of save and the same recorded game. A save state EmuWiz
/// knows only by its file name records no game on either side, so its path
/// and kind decide. That the restore is still the last one of the save, and
/// that the save still holds what it wrote, the core checks next
/// (`refuse_unless_last_restore` and the checksum check in
/// `undo_single_file_restore_inner`).
fn undo_is_for_this_save(
    receipt: &SaveRestoreReceipt,
    target: &SnapshotTarget,
) -> Result<(), String> {
    let binding = &receipt.target_binding;
    let same = binding.target_path == target.location.path
        && binding.artifact_type == target.location.artifact_type
        && binding.game_identity == super::save_snapshots::recorded_identity(target);
    if same {
        Ok(())
    } else if binding.target_path == target.location.path
        && archivefs_core::save_editor::commit::is_editor_receipt(receipt)
    {
        Err("This change was made in the Save Editor, so it is undone there or in History > Save restores, not from this page. Nothing was changed.".into())
    } else {
        // A game identified anew since the restore (or a record with no
        // game) is never stuck: History > Save restores undoes a restore by
        // its own record, and the core still requires the save to hold
        // exactly what that restore wrote.
        Err("This Undo belongs to a restore of another save or another game, so it was not used. Nothing was changed. If this game was identified again since that restore, undo it from History > Save restores, which checks that the save still holds exactly what the restore wrote.".into())
    }
}

fn undo(
    receipt: &SaveRestoreReceipt,
    target: &SnapshotTarget,
    observer: &dyn QuiescenceProvider,
) -> (Result<bool, String>, Option<PathBuf>) {
    match undo_single_file_guarded(receipt, target.emulator, observer) {
        Ok(done) => (Ok(done.opened_during_undo), None),
        Err(error) => (
            Err(refused_on_unwatchable(&error, &target.location.path)
                .unwrap_or_else(|| format!("Undo did not change the save. {}", explain(&error)))),
            damaged_record(&error),
        ),
    }
}

/// Whether a program opened the save meanwhile, and where the newer
/// progress was kept; or why the Undo was refused.
type KeptNewer = Result<(bool, Option<PathBuf>), String>;

/// The damaged restore record an Undo was refused for, if that was why.
fn damaged_record(error: &archivefs_core::save_snapshots::SaveRestoreError) -> Option<PathBuf> {
    use archivefs_core::save_snapshots::{SaveRestoreError, SaveRestoreRefusal};
    match error {
        SaveRestoreError::Refused(SaveRestoreRefusal::DamagedRestoreRecord(path)) => {
            Some(path.clone())
        }
        _ => None,
    }
}

fn undo_keeping_newer(
    receipt: &SaveRestoreReceipt,
    target: &SnapshotTarget,
    dirs: &Dirs,
    observer: &dyn QuiescenceProvider,
) -> (KeptNewer, Option<PathBuf>) {
    let keep = NewerProgressKeep {
        backup_root: dirs.backup_root.clone(),
        now_unix_seconds: now(),
    };
    match undo_single_file_keeping_newer_guarded(receipt, target.emulator, observer, &keep) {
        Ok(done) => (
            Ok((done.opened_during_undo, done.newer_progress_kept)),
            None,
        ),
        Err(error) => (
            Err(refused_on_unwatchable(&error, &target.location.path)
                .unwrap_or_else(|| format!("Undo did not change the save. {}", explain(&error)))),
            damaged_record(&error),
        ),
    }
}

/// The shared sentence when the writer could not tell whether anything is
/// using the save because of the drive it is on (never "close the emulator").
pub(super) fn refused_on_unwatchable(
    error: &archivefs_core::save_snapshots::SaveRestoreError,
    save: &Path,
) -> Option<String> {
    use archivefs_core::save_snapshots::{SaveRestoreError, SaveRestoreRefusal};
    (matches!(
        error,
        SaveRestoreError::Refused(SaveRestoreRefusal::EmulatorStateUnknown)
    ) && archivefs_core::save_storage_guard::on_unwatchable_storage(save))
    .then(archivefs_core::save_storage_guard::refused_here)
}

fn explain(error: &archivefs_core::save_snapshots::SaveRestoreError) -> String {
    use archivefs_core::save_snapshots::{SaveRestoreError, SaveRestoreRefusal};
    match error {
        SaveRestoreError::Refused(SaveRestoreRefusal::RollbackFailed) => {
            "The restore failed and could not be reversed safely. Your pre-restore backup is kept in EmuWiz's restore-backups folder; do not start the emulator until you have checked the save.".into()
        }
        SaveRestoreError::Refused(SaveRestoreRefusal::DamagedRestoreRecord(path)) => format!(
            "The restore record {} in {} is damaged and may belong to this save, so EmuWiz cannot tell whether a later restore of this save is still in place. EmuWiz never removes it. If you set it aside (it is moved into a folder beside it, not deleted), Undo is judged again from the other records. Nothing was changed.",
            path.file_name().map_or_else(|| path.display().to_string(), |name| name.to_string_lossy().into_owned()),
            path.parent().map_or_else(String::new, |folder| folder.display().to_string()),
        ),
        SaveRestoreError::Refused(reason) => format!("Reason: {reason}. Nothing was changed."),
        other => format!("{other}. Check the save before starting the emulator."),
    }
}

/// SHA-256 of the save as it is now: a regular file of a sane size.
fn live_sha256(path: &Path) -> Option<String> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.len() > 64 * 1024 * 1024
    {
        return None;
    }
    let mut hasher = Sha256::new();
    let mut file = fs::File::open(path).ok()?;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer).ok()?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Some(
        hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
    )
}

/// The newest restore of `path`, when the save has been played since it: the
/// file holds neither the bytes it published nor the bytes it replaced. A
/// restore whose Undo really finished is never offered again, however much
/// is played afterwards; one whose Undo failed still is. Undoing
/// it replaces that newer progress, so the page offers it only through the
/// explained, explicit step (never the plain Undo). Only the newest restore
/// of the file counts: an older one is never offered over a later one.
pub(super) fn played_since_receipt(
    receipt_root: &Path,
    backup_root: &Path,
    path: &Path,
) -> Option<Box<SaveRestoreReceipt>> {
    let hash = live_sha256(path)?;
    list_single_file_restore_receipts(receipt_root, backup_root)
        .into_iter()
        .find(|receipt| receipt.target_binding.target_path == path)
        .inspect(|receipt| archivefs_core::save_snapshots::settle_undo_from_save(receipt, &hash))
        .filter(|receipt| {
            receipt.rollback_eligible
                && !archivefs_core::save_snapshots::single_file_restore_undo_finished(receipt)
                && receipt.post_restore_actual_sha256 != hash
                && receipt.pre_restore_target_sha256.as_deref() != Some(hash.as_str())
        })
        .map(Box::new)
}

/// Newest receipt for `path` that is still undoable: it targets exactly this
/// file and the file still holds the bytes that restore published. Receipts
/// that do not match (for example one left by a restore that never published)
/// are skipped, so they cannot hide an earlier valid Undo.
pub(super) fn undoable_receipt(
    receipt_root: &Path,
    backup_root: &Path,
    path: &Path,
) -> Option<Box<SaveRestoreReceipt>> {
    let hash = live_sha256(path)?;
    let matching = list_single_file_restore_receipts(receipt_root, backup_root)
        .into_iter()
        .filter(|receipt| {
            receipt.target_binding.target_path == path
                && receipt.rollback_eligible
                && receipt.post_restore_actual_sha256 == hash
        });
    newest_not_undone(matching).map(Box::new)
}

/// Review B1 (2026-12-24): the newest of these whose Undo is not finished,
/// so undoing restores of A, B and A again in turn reaches the save from
/// before them instead of swapping A and B for ever. A finished one only
/// when there is no other: an older EmuWiz marked `.undone` before it wrote.
pub(super) fn newest_not_undone(
    newest_first: impl Iterator<Item = SaveRestoreReceipt>,
) -> Option<SaveRestoreReceipt> {
    archivefs_core::save_snapshots::newest_not_undone(newest_first)
}

/// Apply a worker result to the UI state. Returns the activity message.
/// Settles a finished restore job. Returns the message to record and whether
/// the step succeeded: a refused or failed restore, Undo or preview must reach
/// Activity as a failure, never as "Finished".
pub(super) fn receive(app: &mut super::App, id: u64, outcome: Outcome) -> (String, bool) {
    // Pressed on a page that shows another game now: the confirmation or
    // result is not opened on this one (the feedback stays with its save).
    let moved = app
        .saves_states
        .single_file
        .started_for
        .take()
        .is_some_and(|started| Some(started) != app.saves_states.snapshots.wanted);
    let answer = receive_outcome(app, id, outcome);
    if moved {
        app.saves_states.single_file.flow = Flow::Idle;
    }
    answer
}

fn receive_outcome(app: &mut super::App, id: u64, outcome: Outcome) -> (String, bool) {
    let state = &mut app.saves_states.single_file;
    if state.job == Some(id) {
        state.job = None;
    }
    // Re-read history so the new file state and Undo are shown.
    app.saves_states.snapshots.loaded_for = None;
    let state = &mut app.saves_states.single_file;
    match outcome {
        Outcome::Prepared(Ok(preview)) => {
            let message = "Restore preview ready. Nothing has been changed.".to_string();
            state.flow = Flow::Confirm(preview);
            state.feedback = None;
            (message, true)
        }
        Outcome::Prepared(Err(error)) => {
            state.flow = Flow::Idle;
            state.feedback = None;
            (error, false)
        }
        Outcome::Applied {
            target,
            result,
            working_copy_of,
        } => match result {
            Ok((receipt, opened)) => {
                let message = match (&working_copy_of, opened) {
                    (Some(original), false) => format!(
                        "Working copy restored and verified: {}. Its previous contents were backed up; Undo is available. The save the game uses ({}) was not changed.",
                        target.location.path.display(),
                        original.display()
                    ),
                    (Some(original), true) => format!(
                        "The working copy at {} was restored, but a program may have opened it during the restore. Check the copy; Undo is available. The save the game uses ({}) was not changed.",
                        target.location.path.display(),
                        original.display()
                    ),
                    (None, true) => "The save was restored, but a program may have opened it during the restore. Close the emulator and check the save; Undo is available.".to_string(),
                    (None, false) => "Save restored and verified. Your previous save was backed up; Undo is available.".to_string(),
                };
                state.feedback = Some((target.location.path.clone(), !opened, message.clone()));
                state.flow = Flow::Done {
                    receipt,
                    target,
                    opened_during: opened,
                    undone: false,
                };
                // A write that may have raced an open emulator needs the
                // person's check: Activity says so too, not "Finished".
                (message, !opened)
            }
            Err(error) => {
                state.feedback = Some((target.location.path.clone(), false, error.clone()));
                state.flow = Flow::Idle;
                (error, false)
            }
        },
        Outcome::Undone {
            receipt,
            target,
            result,
            damaged,
        } => match result {
            Ok(opened) => {
                let message = if opened {
                    "The previous save was put back, but a program may have opened it meanwhile. Check the save before playing.".to_string()
                } else {
                    "Undo complete: the save you had before the restore is back and verified."
                        .to_string()
                };
                state.feedback = Some((target.location.path.clone(), !opened, message.clone()));
                state.flow = Flow::Done {
                    receipt,
                    target,
                    opened_during: opened,
                    undone: true,
                };
                (message, !opened)
            }
            Err(error) => {
                state.feedback = Some((target.location.path.clone(), false, error.clone()));
                state.damaged = damaged.map(|record| (target.location.path.clone(), record, false));
                if !matches!(state.flow, Flow::Done { .. }) {
                    state.flow = Flow::Done {
                        receipt,
                        target,
                        opened_during: false,
                        undone: false,
                    };
                }
                (error, false)
            }
        },
        Outcome::UndoneKeepingNewer {
            receipt,
            target,
            result,
            damaged,
        } => match result {
            Ok((opened, kept)) => {
                let kept_note = kept
                    .map(|path| {
                        format!(
                            " The progress you made since the restore is kept, verified, in {}.",
                            path.display()
                        )
                    })
                    .unwrap_or_default();
                let message = if opened {
                    format!(
                        "The save from before the restore was put back, but a program may have opened it meanwhile. Check the save before playing.{kept_note}"
                    )
                } else {
                    format!(
                        "Undo complete: the save you had before the restore is back and verified.{kept_note}"
                    )
                };
                state.feedback = Some((target.location.path.clone(), !opened, message.clone()));
                state.flow = Flow::Done {
                    receipt,
                    target,
                    opened_during: opened,
                    undone: true,
                };
                (message, !opened)
            }
            Err(error) => {
                // Nothing was changed: the page offers the step again from
                // the re-read save, never a plain Undo that would refuse.
                state.feedback = Some((target.location.path.clone(), false, error.clone()));
                state.damaged = damaged.map(|record| (target.location.path.clone(), record, false));
                state.flow = Flow::Idle;
                (error, false)
            }
        },
    }
}

/// A job ended without an outcome (worker error or cancellation): release
/// the job slot so Restore and Undo work again, drop a stale Confirm, and say
/// inline that the step did not finish. Done keeps Undo reachable.
pub(super) fn job_failed(app: &mut super::App, error: &str) {
    let state = &mut app.saves_states.single_file;
    state.job = None;
    if let Some(path) = state.flow.path().map(Path::to_path_buf) {
        if matches!(state.flow, Flow::Confirm(_) | Flow::ConfirmNewer { .. }) {
            state.flow = Flow::Idle;
        }
        state.feedback = Some((
            path,
            false,
            format!(
                "The step did not finish. Check the save before restoring again; Undo stays available if a restore completed. {error}"
            ),
        ));
    }
    app.saves_states.snapshots.loaded_for = None;
}

/// Start a Prepare job for the chosen snapshot.
pub(super) fn begin_preview(app: &mut super::App, snapshot: SaveSnapshot, target: SnapshotTarget) {
    begin_preview_into(app, snapshot, target, None);
}

/// [`begin_preview`], or into a working copy of the save (`target` at the copy).
pub(super) fn begin_preview_into(
    app: &mut super::App,
    snapshot: SaveSnapshot,
    target: SnapshotTarget,
    working_copy: Option<Box<archivefs_core::save_storage_guard::WorkingCopy>>,
) {
    // Without EmuWiz's data folder no record is found: a state is Unknown.
    let records = app
        .saves_states
        .single_file
        .dirs()
        .map(|dirs| dirs.record_root)
        .unwrap_or_default();
    // A tick given for another restore never carries over.
    app.saves_states.single_file.owner_ack = false;
    let job = for_shown_game(
        app,
        Job::Prepare {
            snapshot: Box::new(snapshot),
            target: Box::new(target),
            records,
            working_copy,
        },
    );
    app.start_single_file_restore("Previewing a save restore", job);
}

/// After an Undo was refused for a damaged restore record (owner
/// 2026-12-24): "Set this damaged record aside…", confirmed, moves it into a
/// folder beside it (never deleted, never over a file); History lists it with
/// Put it back. A small local folder of EmuWiz's own records.
fn damaged_record_offer(ui: &mut egui::Ui, app: &mut super::App, path: &Path) {
    let Some((save, record, confirming)) = app.saves_states.single_file.damaged.clone() else {
        return;
    };
    if save != path {
        return;
    }
    if !confirming {
        if ui.button(SET_ASIDE_OFFER).clicked() {
            app.saves_states.single_file.damaged = Some((save, record, true));
        }
        return;
    }
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.label(format!("Set aside {}?", record.display()));
        ui.label(SET_ASIDE_CONFIRM);
        ui.horizontal(|ui| {
            if ui.button("Set it aside").clicked() {
                let message = match archivefs_core::save_snapshots::set_aside_damaged_restore_record(&record) {
                    Ok(kept) => (true, format!(
                        "The damaged record was moved to {}. Nothing was deleted; History > Save restores can put it back. Press Undo again: it is judged afresh from the other records.",
                        kept.display()
                    )),
                    Err(why) => (false, why),
                };
                app.saves_states.single_file.feedback = Some((save.clone(), message.0, message.1));
                app.saves_states.single_file.damaged = None;
            }
            if ui.button("Cancel").clicked() {
                app.saves_states.single_file.damaged = Some((save.clone(), record.clone(), false));
            }
        });
    });
}

pub(super) const SET_ASIDE_OFFER: &str = "Set this damaged record aside\u{2026}";
pub(super) const SET_ASIDE_CONFIRM: &str = "It is moved into a \"set-aside\" folder beside it, not deleted, and History can put it back. Afterwards EmuWiz can no longer tell whether that record was a later restore of this save: Undo is then judged from the other records and from whether the save still holds exactly what the restore wrote.";

/// Preview / Done / feedback for the record at `path`.
pub(super) fn show_flow(ui: &mut egui::Ui, app: &mut super::App, path: &Path) {
    // A step already running goes on; a new one waits for this game's own
    // list to be read again (owner: "until the current game's history loads
    // successfully").
    let reading = super::save_snapshots::own_list_being_read(&app.saves_states.snapshots);
    // Cancel and Dismiss write nothing: never held up by the reading.
    let busy = app.saves_states.single_file.job.is_some();
    let step_busy = busy || reading;
    if reading
        && app.saves_states.single_file.job.is_none()
        && app.saves_states.single_file.flow.path() == Some(path)
    {
        ui.weak(super::save_snapshots::READ_AGAIN_WAIT);
    }
    if let Some((feedback_path, ok, message)) = &app.saves_states.single_file.feedback
        && feedback_path == path
    {
        let color = if *ok {
            crate::ui::theme::success(ui)
        } else {
            crate::ui::theme::warning(ui)
        };
        ui.colored_label(color, message);
    }
    damaged_record_offer(ui, app, path);
    let flow = app.saves_states.single_file.flow.clone();
    if flow.path() != Some(path) {
        return;
    }
    match flow {
        Flow::Idle => {}
        Flow::Confirm(preview) => {
            let mut confirm = false;
            let mut cancel = false;
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.strong("Review this restore");
                if preview.snapshot.manifest.made_while_unsure {
                    crate::ui::components::status_badge(
                        ui,
                        archivefs_core::save_snapshots::CHECKED_COPY,
                        crate::ui::components::StatusTone::Warning,
                    );
                    ui.label(
                        egui::RichText::new(archivefs_core::save_snapshots::MADE_WHILE_UNSURE)
                            .color(crate::ui::theme::warning(ui)),
                    );
                }
                match &preview.working_copy_of {
                    Some(original) => {
                        ui.strong(format!(
                            "Working copy: {}",
                            preview.target.location.path.display()
                        ));
                        ui.label(format!(
                            "This changes only your working copy. The game still uses the original save at {}, which is not changed.",
                            original.display()
                        ));
                    }
                    None => {
                        ui.label(format!("Save file: {}", preview.target.location.path.display()));
                    }
                }
                ui.label(format!(
                    "Snapshot taken {} · {} bytes · checksum verified.",
                    format_unix_seconds(preview.snapshot.manifest.snapshot_unix_seconds),
                    preview.snapshot_bytes
                ));
                match preview.current_bytes {
                    Some(bytes) => ui.label(format!(
                        "Your current save: {bytes} bytes{}.",
                        preview
                            .current_modified
                            .map(|t| format!(", last changed {}", format_unix_seconds(t)))
                            .unwrap_or_default()
                    )),
                    None => ui.label("Your current save file is missing."),
                };
                if preview.identical {
                    ui.label("The snapshot is identical to your current save. There is nothing to restore.");
                } else {
                    ui.label("Restoring replaces this one file with the snapshot. Your current save is first copied to a verified backup, and Undo puts it back. No other save is touched.");
                }
                if snes9x_state(&preview.target) {
                    ui.colored_label(crate::ui::theme::warning(ui), STATE_COMPATIBILITY_UNKNOWN);
                }
                if preview.current_newer && !preview.identical {
                    ui.colored_label(
                        crate::ui::theme::warning(ui),
                        "Your current save is newer than this snapshot: any progress made since the snapshot will be replaced (it stays in the backup).",
                    );
                }
                match &preview.state {
                    Some(StateCompatibility::Verified) => {
                        ui.label("Save state: a state with this game's file name was written while EmuWiz ran this game, with the RetroArch build and core EmuWiz last started this game with, and neither has changed since. The file name is a likely match, not proof that it is this game's.");
                    }
                    Some(StateCompatibility::Unknown(reason)) => {
                        ui.colored_label(
                            crate::ui::theme::warning(ui),
                            format!("Save state of unknown compatibility: {reason}. It may not load, or may load wrongly. Try restore puts it back anyway; your current state is backed up first and Undo returns it."),
                        );
                    }
                    Some(StateCompatibility::Incompatible(_)) | None => {}
                }
                if preview.target.owner_unproven {
                    ui.colored_label(
                        crate::ui::theme::warning(ui),
                        "The current file at this path is not proved to be this game's save. Restoring replaces it; it is copied to a verified backup first, and Undo puts it back.",
                    );
                    ui.checkbox(
                        &mut app.saves_states.single_file.owner_ack,
                        "I understand: replace the current file with this backup",
                    );
                }
                for refusal in &preview.preflight.refusals {
                    ui.colored_label(crate::ui::theme::warning(ui), format!("Blocked: {refusal}."));
                }
                if preview.preflight.quiescence != SaveQuiescenceRequirement::ConfirmedClosed {
                    ui.weak("EmuWiz checks again immediately before writing, and refuses if RetroArch is running or the save is open.");
                }
                ui.horizontal_wrapped(|ui| {
                    confirm = ui
                        .add_enabled(
                            !step_busy
                                && preview.preflight.ready()
                                && !preview.identical
                                && (!preview.target.owner_unproven
                                    || app.saves_states.single_file.owner_ack),
                            egui::Button::new(confirm_text(preview.state.as_ref())),
                        )
                        .clicked();
                    cancel = ui.add_enabled(!busy, egui::Button::new("Cancel")).clicked();
                });
            });
            if cancel || confirm {
                app.saves_states.single_file.owner_ack = false;
            }
            if cancel {
                app.saves_states.single_file.flow = Flow::Idle;
            } else if confirm && let Some(dirs) = app.saves_states.single_file.dirs() {
                let job = for_shown_game(app, Job::Apply { preview, dirs });
                app.start_single_file_restore("Restoring a save", job);
            }
        }
        Flow::ConfirmNewer { receipt, target } => {
            let mut confirm = false;
            let mut cancel = false;
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.strong("Undo this restore and replace the progress made since?");
                ui.label(format!("Save file: {}", target.location.path.display()));
                ui.colored_label(
                    crate::ui::theme::warning(ui),
                    "You have played this game since the restore, so this save now holds progress the restore did not put there. Undo puts back the save you had before the restore, and that newer progress is replaced.",
                );
                ui.label("First, EmuWiz copies the save as it is now to a verified backup in its restore-backups folder. If that copy cannot be made and checked, nothing is changed. The save is checked again immediately before it is replaced.");
                ui.weak("EmuWiz refuses if RetroArch is running or the save is open. Nothing happens until you confirm.");
                ui.horizontal_wrapped(|ui| {
                    confirm = ui
                        .add_enabled(!step_busy, egui::Button::new("Undo and keep my newer progress"))
                        .clicked();
                    cancel = ui.add_enabled(!busy, egui::Button::new("Cancel")).clicked();
                });
            });
            if cancel {
                app.saves_states.single_file.flow = Flow::Idle;
            } else if confirm && let Some(dirs) = app.saves_states.single_file.dirs() {
                let job = for_shown_game(
                    app,
                    Job::UndoKeepingNewer {
                        receipt,
                        target,
                        dirs,
                    },
                );
                app.start_single_file_restore(
                    "Undoing a save restore and keeping newer progress",
                    job,
                );
            }
        }
        Flow::Done {
            receipt,
            target,
            undone,
            opened_during,
        } => {
            if opened_during {
                ui.colored_label(
                    crate::ui::theme::warning(ui),
                    "A program may have opened this save while it was being changed. Close the emulator and check the save before playing.",
                );
            }
            if undone {
                if ui.button("Dismiss").clicked() {
                    app.saves_states.single_file.flow = Flow::Idle;
                }
            } else if ui
                .add_enabled(!step_busy, egui::Button::new("Undo this restore"))
                .on_hover_text("Puts back the save you had before this restore, if the file has not changed since.")
                .clicked()
            {
                let job = for_shown_game(app, Job::Undo { receipt, target });
                app.start_single_file_restore("Undoing a save restore", job);
            }
        }
    }
}

/// The confirm button's words: a state of unknown compatibility is put back
/// only by choosing Try restore by name.
pub(super) fn confirm_text(state: Option<&StateCompatibility>) -> &'static str {
    match state {
        Some(StateCompatibility::Unknown(_)) => "Try restore",
        _ => "Confirm restore",
    }
}

#[cfg(test)]
mod tests;

/// Snapshot ids of multi-disc carry-overs
/// (`archivefs_core::launch::multidisc_saves::carry_over`).
const CARRIED_PREFIX: &str = "carried-";

/// The newest undoable carry-over for each playlist save: its file still
/// holds the bytes the carry-over published.
pub(super) fn carried_receipts(receipt_root: &Path, backup_root: &Path) -> Vec<SaveRestoreReceipt> {
    let mut seen = std::collections::BTreeSet::new();
    list_single_file_restore_receipts(receipt_root, backup_root)
        .into_iter()
        .filter(|receipt| receipt.snapshot_id.starts_with(CARRIED_PREFIX))
        .filter(|receipt| seen.insert(receipt.target_binding.target_path.clone()))
        .filter_map(|receipt| {
            let path = receipt.target_binding.target_path.clone();
            undoable_receipt(receipt_root, backup_root, &path)
                .filter(|undoable| undoable.transaction_id == receipt.transaction_id)
                .map(|undoable| *undoable)
        })
        .collect()
}

/// The Saves page's list of multi-disc saves carried over at Play, each with
/// its Undo (owner 2026-12-06: "Ensure its Undo appears on the Saves page").
/// Read again at most every few seconds and after each restore job.
pub(super) fn show_carried(ui: &mut egui::Ui, app: &mut super::App, game_id: Option<i64>) {
    let state = &mut app.saves_states.single_file;
    let stale = state
        .carried_read
        .is_none_or(|read| read.elapsed() > std::time::Duration::from_secs(3));
    if stale && state.job.is_none() {
        state.carried_read = Some(std::time::Instant::now());
        state.carried = state
            .dirs()
            .map(|dirs| carried_receipts(&dirs.receipt_root, &dirs.backup_root))
            .unwrap_or_default();
    }
    // On a game page only this game's own carry-overs (onto one of the save
    // places its page shows), and only once the page shows this game; the
    // general Saves page lists them all.
    let carried: Vec<SaveRestoreReceipt> = match game_id {
        None => state.carried.clone(),
        Some(game_id) => {
            let snapshots = &app.saves_states.snapshots;
            match (&snapshots.shown, snapshots.wanted) {
                (Some(shown), Some((wanted, _))) if wanted == game_id => state
                    .carried
                    .iter()
                    .filter(|receipt| {
                        shown.targets.iter().any(|target| {
                            target.location.path == receipt.target_binding.target_path
                        })
                    })
                    .cloned()
                    .collect(),
                _ => Vec::new(),
            }
        }
    };
    if carried.is_empty() {
        return;
    }
    let busy = app.saves_states.single_file.job.is_some();
    let mut undo = None;
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.strong("Multi-disc saves carried over");
        ui.small("Saves you chose at Play for a multi-disc game, copied to the name its playlist uses. The save you picked was not changed.");
        for receipt in &carried {
            let path = &receipt.target_binding.target_path;
            ui.horizontal_wrapped(|ui| {
                let name = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                ui.label(format!(
                    "{name} · carried over {}",
                    format_unix_seconds(receipt.applied_unix_seconds)
                ));
                if ui
                    .add_enabled(!busy, egui::Button::new("Undo carry-over"))
                    .on_hover_text(if receipt.target_was_missing {
                        "Takes the copied save away again; there was no save under this name before."
                    } else {
                        "Puts back the save that was under this name before the carry-over."
                    })
                    .clicked()
                {
                    undo = Some(Box::new(receipt.clone()));
                }
            });
            show_flow(ui, app, path);
        }
    });
    if let Some(receipt) = undo {
        let target = carried_target(&receipt);
        app.saves_states.single_file.carried_read = None;
        let job = Job::Undo {
            receipt,
            target: Box::new(target),
        };
        let job = if game_id.is_some() {
            for_shown_game(app, job)
        } else {
            job
        };
        app.start_single_file_restore("Undoing a save carry-over", job);
    }
}

#[cfg(test)]
pub(super) fn carried_target_for_tests(receipt: &SaveRestoreReceipt) -> SnapshotTarget {
    carried_target(receipt)
}

/// The restore target a carry-over wrote: RetroArch battery save at the
/// playlist's save name.
fn carried_target(receipt: &SaveRestoreReceipt) -> SnapshotTarget {
    use archivefs_core::persistent_state_inventory::StateEmulator;
    use archivefs_core::save_snapshots::{SaveLocation, SaveProvenance};
    let binding = &receipt.target_binding;
    SnapshotTarget {
        location: SaveLocation {
            path: binding.target_path.clone(),
            emulator: binding.emulator.clone(),
            profile: binding.profile.clone(),
            artifact_type: SaveArtifactType::Sram,
            provenance: SaveProvenance::EmulatorProfile,
        },
        emulator: StateEmulator::RetroArch,
        game_identity: binding.game_identity.clone().unwrap_or_default(),
        platform: String::new(),
        owner_unproven: false,
    }
}
