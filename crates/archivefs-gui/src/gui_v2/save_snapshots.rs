//! Game-specific save snapshots on the Blue Saves page.
//!
//! History, integrity and freshness come from
//! `archivefs_core::save_snapshots::history`, computed by the worker. Creation
//! uses the reviewed `create_snapshot` copy and is offered only when the
//! emulator's closure is proven by a reviewed observer (PCSX2, RetroArch and FS-UAE).
//! Snapshots never write to a live save. Restore is offered only for
//! single-file SRAM with verified cartridge association (see
//! `single_file_restore`); other save types keep their own routes.

use super::{
    App,
    guidance::{self, GuidanceCategory, GuidanceTip, MascotState},
    library::Game,
};
use crate::ui::{
    components::{StatusTone, status_badge},
    theme,
};
use archivefs_core::save_library::pre_cheat::is_pre_cheat;
use archivefs_core::{
    game_identity::IdentityStatus,
    memory_card_inventory::restore_guard::LeasePatience,
    persistent_state_inventory::{
        PersistentStateRecord, PersistentStateType, SAVE_STATE_VERSION_WARNING, StateEmulator,
    },
    save_snapshots::{
        EmulatorUseStatus, SaveArtifactType, SaveLocation, SaveProvenance, SaveRestoreConflict,
        SaveSnapshot, SaveSnapshotError, SaveSnapshotRequest,
        history::{
            SnapshotFreshness, SnapshotHistoryEntry, SnapshotIntegrity, history_for_location,
            nearest_existing_directory, snapshot_closure_supported, snapshot_emulator_use_within,
        },
        tree_restore::safety::{FilesystemSpace, QuiescenceProvider, RestoreSpaceProvider},
    },
};
use eframe::egui;
use std::{collections::BTreeMap, path::PathBuf};

/// A disabled hover only when there is a reason to give.
trait DisabledReason {
    fn on_disabled_hover_text_if(self, reason: Option<&str>) -> Self;
}

impl DisabledReason for egui::Response {
    fn on_disabled_hover_text_if(self, reason: Option<&str>) -> Self {
        match reason {
            Some(reason) => self.on_disabled_hover_text(reason),
            None => self,
        }
    }
}

/// Why restore is not offered from this page.
pub(super) const RESTORE_UNAVAILABLE: &str = "Restoring a snapshot is not available here yet. EmuWiz cannot yet prove the emulator is closed for a safe write, and only a few save types have a reviewed restore with backup and Undo. Your snapshots are kept unchanged.";

/// One live save this game may snapshot, with everything the snapshot and
/// comparison need. Built only from explicit verified identity evidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SnapshotTarget {
    pub(super) location: SaveLocation,
    pub(super) emulator: StateEmulator,
    pub(super) game_identity: String,
    pub(super) platform: String,
    /// A pre-cheat backup going back to where it was kept from: the file there
    /// now is not proved to be this game's save, so restoring it needs the
    /// warning and an explicit confirm (owner 2026-12-02).
    pub(super) owner_unproven: bool,
}

#[derive(Clone, Debug, Default)]
pub(super) struct RecordSnapshots {
    pub(super) entries: Vec<SnapshotHistoryEntry>,
    pub(super) emulator_use: Option<EmulatorUseStatus>,
    /// The newest single-file restore that can still be undone.
    pub(super) undoable: Option<Box<archivefs_core::save_snapshots::SaveRestoreReceipt>>,
    /// The newest restore of this save when the game was played since: its
    /// Undo is offered only through an explained step that keeps the newer
    /// progress first (never the plain Undo).
    pub(super) played_since: Option<Box<archivefs_core::save_snapshots::SaveRestoreReceipt>>,
    /// The save is on a drive where EmuWiz cannot make sure nothing else is
    /// using it, and the writers' own check cannot tell: restore, Undo and
    /// snapshots would all refuse, so they are disabled with the reason
    /// before any preview, and the copy to this computer is offered.
    pub(super) unwatchable: Option<archivefs_core::save_storage_guard::UnwatchableSave>,
    /// EmuWiz's verified working copies of this save on this computer,
    /// newest first, each with the restore into it that can still be undone.
    pub(super) working_copies: Vec<CopyEntry>,
}

#[derive(Clone, Debug)]
pub(super) struct CopyEntry {
    pub(super) copy: archivefs_core::save_storage_guard::WorkingCopy,
    pub(super) undoable: Option<Box<archivefs_core::save_snapshots::SaveRestoreReceipt>>,
}

/// The restore target for a working copy: the same save, at the copy.
pub(super) fn copy_target(
    target: &SnapshotTarget,
    copy: &archivefs_core::save_storage_guard::WorkingCopy,
) -> SnapshotTarget {
    let mut on_copy = target.clone();
    on_copy.location.path = copy.copy.clone();
    on_copy
}

/// "Copy this save to this computer" on the page: one copy at a time.
#[derive(Default)]
pub(super) struct LocalCopyState {
    pub(super) job: Option<u64>,
    /// The save the running or last copy was made from.
    pub(super) original: Option<PathBuf>,
    /// That save is listed under the game only by its file name: the copy is
    /// not remembered as a working copy and claims no owner.
    pub(super) untied: bool,
    pub(super) result: Option<
        Result<
            archivefs_core::save_storage_guard::LocalCopy,
            archivefs_core::save_storage_guard::CopyStopped,
        >,
    >,
}

#[derive(Clone, Debug, Default)]
pub(super) struct SnapshotReport {
    pub(super) records: BTreeMap<PathBuf, RecordSnapshots>,
    pub(super) warnings: Vec<String>,
    /// This game's backups taken before cheats that no live save above lists.
    pub(super) pre_cheat: Vec<(
        archivefs_core::save_snapshots::SaveSnapshot,
        archivefs_core::save_library::pre_cheat::BackupMatch,
    )>,
    /// The persisted Undo for a save a backup taken before cheats was
    /// restored onto, keyed by that save's path, so Undo is still offered
    /// after the app restarts.
    pub(super) pre_cheat_undo:
        BTreeMap<PathBuf, Box<archivefs_core::save_snapshots::SaveRestoreReceipt>>,
    /// Why this game's saves or backups could not be read (a save's folder
    /// gone, the backups' folder unreadable): then nothing is listed.
    pub(super) unreadable: Option<String>,
    /// Saves of this game whose folder cannot be read now, with the reason:
    /// nothing of them is offered; this game's other saves are.
    pub(super) unreadable_saves: BTreeMap<PathBuf, String>,
}

/// The drive check of the battery saves listed under the game only by their
/// file name. Its own job, off the shared queue: a drive that never answers
/// holds up nothing else on the page.
#[derive(Default)]
pub(super) struct UntiedState {
    pub(super) job: Option<u64>,
    /// (game, inventory generation) the check is for.
    pub(super) for_key: Option<(i64, u64)>,
    /// Keyed by path: why each cannot be changed where it is (`None` on an
    /// ordinary drive). A save missing here has no answer (yet).
    pub(super) checked:
        BTreeMap<PathBuf, Option<archivefs_core::save_storage_guard::UnwatchableSave>>,
}

#[derive(Default)]
pub(super) struct SnapshotPanelState {
    pub(super) local_copy: LocalCopyState,
    pub(super) untied: UntiedState,
    /// EmuWiz's managed snapshot root. `None` in tests unless a fixture sets it.
    pub(super) root: Option<PathBuf>,
    pub(super) root_resolved: bool,
    /// The screen pass the Saves page was last drawn in: a page opened
    /// again (not drawn in the pass before) reads its list afresh.
    pub(super) drawn_in: Option<u64>,
    /// (game, inventory generation) the current report belongs to.
    pub(super) loaded_for: Option<(i64, u64)>,
    /// Only ever the history of `wanted`, the game page shown now: cleared
    /// the moment another game (or inventory) is shown, so no other game's
    /// backups, and no Restore or Undo for them, are ever on this page.
    pub(super) report: Option<SnapshotReport>,
    /// (game, inventory generation) of the page shown now.
    pub(super) wanted: Option<(i64, u64)>,
    /// The game page shown now, as the page built it (for the worker's
    /// own check before a Restore or Undo; never taken from `report`).
    pub(super) shown: Option<super::single_file_restore::ShownGame>,
    /// (game, inventory generation) the listed report was read for: set
    /// only when a read for the shown game is accepted. Restore and Undo
    /// go ahead only while it equals `wanted` (a second, independent check
    /// beside clearing the list).
    pub(super) report_for: Option<(i64, u64)>,
    /// (game, inventory generation) the running history read is for: a
    /// result for any other is discarded.
    pub(super) history_for: Option<(i64, u64)>,
    /// When the running history read began (to say, after a while, that a
    /// drive is not answering).
    pub(super) history_started: Option<std::time::Instant>,
    /// Why the shown game's history could not be read (a drive away, for
    /// example): said on the page, with Try again; nothing is listed.
    pub(super) history_problem: Option<String>,
    pub(super) history_job: Option<u64>,
    pub(super) create_job: Option<u64>,
    pub(super) feedback: Option<(bool, String)>,
}

impl SnapshotPanelState {
    fn root(&mut self) -> Option<PathBuf> {
        if !self.root_resolved {
            self.root_resolved = true;
            #[cfg(not(test))]
            {
                self.root = archivefs_core::save_snapshots::default_snapshot_root().ok();
            }
        }
        self.root.clone()
    }
}

/// The snapshot target for a record already associated with `game`, or the
/// reason no snapshot can be offered.
pub(super) fn snapshot_target(
    record: &PersistentStateRecord,
    game: &Game,
) -> Result<SnapshotTarget, &'static str> {
    if let Some(target) = sram_target(record, game) {
        return target;
    }
    let artifact_type = match record.state_type {
        PersistentStateType::MemoryCard => match record.emulator {
            StateEmulator::Pcsx2 | StateEmulator::DuckStation => SaveArtifactType::PsMemoryCard,
            StateEmulator::Dolphin => SaveArtifactType::DolphinMemoryCard,
            _ => SaveArtifactType::MemoryCard,
        },
        PersistentStateType::SaveState => SaveArtifactType::SaveState,
        // EmuWiz's own Snes9x battery save and its clock are SRAM by emulator and name.
        PersistentStateType::NativeSave
            if record.emulator == StateEmulator::Snes9x
                && record
                    .path
                    .extension()
                    .is_some_and(|e| e == "srm" || e == "rtc") =>
        {
            SaveArtifactType::Sram
        }
        // Refined to a directory type by the worker; never guessed as SRAM.
        PersistentStateType::NativeSave => SaveArtifactType::Other,
        PersistentStateType::NandOrVirtualDisk
        | PersistentStateType::ConfigBoundState
        | PersistentStateType::CloudManaged
        | PersistentStateType::Unknown => {
            return Err(
                "This is shared system storage or emulator data, not one game's save, so it is not snapshotted from a game page.",
            );
        }
    };
    // A state's version warning says what a state is; it is shown on the
    // state and in its restore preview, and does not hide it.
    let needs_review = record.warnings.iter().any(|warning| {
        !(artifact_type == SaveArtifactType::SaveState && warning == SAVE_STATE_VERSION_WARNING)
    });
    if needs_review {
        return Err(
            "This save location needs review first. Check the warnings in Advanced details.",
        );
    }
    let report =
        game.archive.identity_report.as_ref().ok_or(
            "This game has no verified identity yet, so EmuWiz cannot tie a snapshot to it.",
        )?;
    let identity = record
        .game_identity
        .iter()
        .filter(|identity| identity.status == IdentityStatus::Verified)
        .find_map(|identity| {
            let value = identity.value.as_deref()?;
            report
                .evidence
                .iter()
                .any(|game_identity| {
                    game_identity.status == IdentityStatus::Verified
                        && game_identity.kind == identity.kind
                        && game_identity.value.as_deref() == Some(value)
                })
                .then(|| format!("{:?}:{value}", identity.kind))
        })
        .ok_or(
            "This save does not share a verified identity with this game, so EmuWiz will not snapshot it here.",
        )?;
    Ok(SnapshotTarget {
        location: save_location(record, artifact_type),
        emulator: record.emulator,
        game_identity: identity,
        platform: game.platform.clone(),
        owner_unproven: false,
    })
}

/// A RetroArch SRAM file whose origin was captured with a verified cartridge
/// that is this game's own verified identity. Anything weaker (no capture,
/// needs-review, a different cartridge, a directory) returns `None` and falls
/// through to the generic path, which never treats a file as SRAM.
fn sram_target(
    record: &PersistentStateRecord,
    game: &Game,
) -> Option<Result<SnapshotTarget, &'static str>> {
    use archivefs_core::{game_identity::IdentityKind, sram_provenance::OriginState};
    let origin = record.sram_origin.as_ref()?;
    if record.state_type != PersistentStateType::NativeSave
        || record.emulator != StateEmulator::RetroArch
        || origin.state != OriginState::Associated
        || origin.context.cartridge_identity.kind != IdentityKind::LooseRomSha256
        || origin.context.cartridge_identity.status != IdentityStatus::Verified
        || origin.context.cartridge_identity.value.as_ref()
            != Some(&origin.context.cartridge.sha256)
    {
        return None;
    }
    if !record.warnings.is_empty() {
        return Some(Err(
            "This save location needs review first. Check the warnings in Advanced details.",
        ));
    }
    let sha = &origin.context.cartridge.sha256;
    // The same join that puts this record on the game's page: sealed capture
    // evidence bound to this game's exact file, refusing any disagreeing
    // cached digest or incomplete inspection. No filename or title joins.
    let own = super::saves_states::record_belongs_to_game(record, game);
    if !own {
        return Some(Err(
            "This save was made with a cartridge that is not this game's verified file, so EmuWiz will not snapshot or restore it here.",
        ));
    }
    Some(Ok(SnapshotTarget {
        location: save_location(record, SaveArtifactType::Sram),
        emulator: record.emulator,
        game_identity: format!("LooseRomSha256:{sha}"),
        platform: game.platform.clone(),
        owner_unproven: false,
    }))
}

/// The snapshot location for a live record, keyed by its emulator profile.
/// Shared with Cheat Finder's pre-cheat protection, so both name it alike.
pub(super) fn save_location(
    record: &PersistentStateRecord,
    artifact_type: SaveArtifactType,
) -> SaveLocation {
    archivefs_core::save_library::pre_cheat::location_for(record, artifact_type)
}

/// Worker: one game's whole save history, as its page lists it: the
/// snapshots of its save places and the backups taken before cheats (the
/// history read and the check before a Restore or Undo use this same read).
pub(super) fn history_report(
    root: &std::path::Path,
    targets: &[SnapshotTarget],
    game_content: Option<&archivefs_core::save_library::pre_cheat::CataloguedGame>,
    observer: &dyn QuiescenceProvider,
) -> SnapshotReport {
    let restore_roots = archivefs_core::save_snapshots::default_single_file_restore_roots().ok();
    let receipt_roots = restore_roots
        .as_ref()
        .map(|(backups, receipts)| (receipts.as_path(), backups.as_path()));
    history_report_in(root, targets, game_content, observer, receipt_roots)
}

/// [`history_report`] with the restore receipts kept in `receipt_roots`
/// (receipts, backups).
pub(super) fn history_report_in(
    root: &std::path::Path,
    targets: &[SnapshotTarget],
    game_content: Option<&archivefs_core::save_library::pre_cheat::CataloguedGame>,
    observer: &dyn QuiescenceProvider,
    receipt_roots: Option<(&std::path::Path, &std::path::Path)>,
) -> SnapshotReport {
    let (whole, unreadable_saves) = unreadable_places(root, targets);
    // Only the backups' folder unreadable fails the whole game; a save's
    // folder fails only that save.
    if whole.is_some() {
        return SnapshotReport {
            unreadable: whole,
            unreadable_saves,
            ..SnapshotReport::default()
        };
    }
    let mut unreadable_saves = unreadable_saves;
    // Each save's own storage, through the history's gate: a drive that
    // stopped answering after its folder's look is named for that save and
    // holds up nothing (the looks below then run only where it answered).
    for target in targets {
        let path = &target.location.path;
        if unreadable_saves.contains_key(path) {
            continue;
        }
        match archivefs_core::bounded_paths::storage_of(path) {
            archivefs_core::bounded_paths::Storage::NotAnswering => {
                unreadable_saves.insert(
                    path.clone(),
                    format!(
                        "the drive with {} is not answering. If it is disconnected, connect it",
                        path.display()
                    ),
                );
            }
            archivefs_core::bounded_paths::Storage::Disconnected => {
                unreadable_saves.insert(
                    path.clone(),
                    format!(
                        "the drive with {} is disconnected. Connect it and look again",
                        path.display()
                    ),
                );
            }
            _ => {}
        }
    }
    let readable: Vec<SnapshotTarget> = targets
        .iter()
        .filter(|target| !unreadable_saves.contains_key(&target.location.path))
        .cloned()
        .collect();
    let mut report = load_history(root, &readable, observer, receipt_roots);
    report.unreadable_saves = unreadable_saves;
    if let Some(content) = game_content {
        report.pre_cheat = pre_cheat_backups(root, content, targets);
        report.pre_cheat_undo = pre_cheat_undo(&report.pre_cheat, receipt_roots);
    }
    report
}

/// What one bounded look at a folder found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Look {
    Folder,
    NotAFolder,
    Absent,
    Unreadable(String),
    NotAnswering,
    #[cfg_attr(test, allow(dead_code))]
    NotChecked,
}

/// One bounded look at `path` (links followed). In EmuWiz this is the
/// shared bounded reader, which runs EmuWiz itself as its helper; a test
/// program is not that helper, so tests look directly, and may name a folder
/// whose drive does not answer ([`tests_folder_not_answering`]).
#[cfg(not(test))]
fn look(path: &std::path::Path) -> Look {
    use archivefs_core::source_availability::{Bounded, FileKind, SourceProber};
    match SourceProber::live().stat_bounded(path, true) {
        Bounded::Answered(facts) if facts.kind == FileKind::Folder => Look::Folder,
        Bounded::Answered(_) => Look::NotAFolder,
        Bounded::Absent => Look::Absent,
        Bounded::Unreadable(why) => Look::Unreadable(why.to_string()),
        Bounded::Stalled => Look::NotAnswering,
        _ => Look::NotChecked,
    }
}

#[cfg(test)]
thread_local! {
    static NOT_ANSWERING: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Tests: from now on on this thread, `folder` behaves like a drive that
/// does not answer.
#[cfg(test)]
pub(super) fn tests_folder_not_answering(folder: &std::path::Path) {
    NOT_ANSWERING.with(|folders| folders.borrow_mut().push(folder.to_path_buf()));
}

#[cfg(test)]
fn look(path: &std::path::Path) -> Look {
    if NOT_ANSWERING.with(|folders| folders.borrow().iter().any(|f| f == path)) {
        return Look::NotAnswering;
    }
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_dir() => Look::Folder,
        Ok(_) => Look::NotAFolder,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Look::Absent,
        Err(error) => Look::Unreadable(error.to_string()),
    }
}

/// Worker: whether this game's save folders and the backups' folder can be
/// read (one bounded look each). Says a drive is not answering only when
/// that was found out.
fn unreadable_places(
    root: &std::path::Path,
    targets: &[SnapshotTarget],
) -> (Option<String>, BTreeMap<PathBuf, String>) {
    let mut saves = BTreeMap::new();
    // Each folder is looked at once, however many saves it holds.
    let mut looked: BTreeMap<PathBuf, Option<String>> = BTreeMap::new();
    for target in targets {
        let Some(folder) = target.location.path.parent() else {
            continue;
        };
        let answer = looked
            .entry(folder.to_path_buf())
            .or_insert_with(|| folder_problem(folder));
        if let Some(why) = answer {
            saves.insert(target.location.path.clone(), why.clone());
        }
    }
    let whole = match look(root) {
        Look::Folder | Look::Absent => None,
        Look::NotAFolder => Some(format!(
            "the folder EmuWiz keeps backups in, {}, is not a folder",
            root.display()
        )),
        Look::Unreadable(why) => Some(format!(
            "the folder EmuWiz keeps backups in, {}, cannot be read ({why})",
            root.display()
        )),
        Look::NotAnswering => Some(format!(
            "the drive with {} is not answering. If it is disconnected, connect it",
            root.display()
        )),
        Look::NotChecked => Some(format!(
            "the folder EmuWiz keeps backups in, {}, could not be checked just now",
            root.display()
        )),
    };
    (whole, saves)
}

/// Worker: why one save folder cannot be read now (one bounded look).
fn folder_problem(folder: &std::path::Path) -> Option<String> {
    Some(match look(folder) {
        Look::Folder => return None,
        Look::NotAFolder => format!(
            "the folder of this save, {}, is not a folder",
            folder.display()
        ),
        Look::Absent => format!(
            "the folder of this save, {}, cannot be found. If it is on a drive that is not connected, connect it",
            folder.display()
        ),
        Look::Unreadable(why) => format!(
            "the folder of this save, {}, cannot be read ({why})",
            folder.display()
        ),
        Look::NotAnswering => format!(
            "the drive with {} is not answering. If it is disconnected, connect it",
            folder.display()
        ),
        Look::NotChecked => format!(
            "the folder of this save, {}, could not be checked just now",
            folder.display()
        ),
    })
}

/// Worker: list, verify and compare snapshots and observe emulator closure.
pub(super) fn load_history(
    root: &std::path::Path,
    targets: &[SnapshotTarget],
    observer: &dyn QuiescenceProvider,
    receipt_roots: Option<(&std::path::Path, &std::path::Path)>,
) -> SnapshotReport {
    let listing = archivefs_core::save_snapshots::history::list_snapshots_and_checked_copies(root);
    let patience = LeasePatience::whole_job();
    let records = targets
        .iter()
        .map(|target| {
            // The same observation the writers make (`observe_card_now`), so
            // "cannot change here" is said exactly when they would refuse.
            let emulator_use = emulator_use_through_gate(
                target.emulator,
                &target.location.path,
                observer,
                &patience,
            );
            // Each look through the history's gate (review F3): the copies
            // where EmuWiz keeps them, the receipts by the save's own bytes.
            let copies_root = archivefs_core::save_storage_guard::working_copy_root_beside(root);
            let save = target.location.path.clone();
            let working_copies = gated(&copies_root.clone(), move || {
                archivefs_core::save_storage_guard::working_copies_of(&copies_root, &save)
            })
            .unwrap_or_default()
            .into_iter()
            .map(|copy| CopyEntry {
                undoable: receipt_roots
                    .filter(|_| super::single_file_restore::restorable(target))
                    .and_then(|(receipts, backups)| {
                        receipt_through_gate(receipts, backups, &copy.copy, false)
                    }),
                copy,
            })
            .collect();
            (
                target.location.path.clone(),
                RecordSnapshots {
                    entries: history_for_location(
                        &listing,
                        &target.location,
                        &target.game_identity,
                    ),
                    emulator_use: Some(emulator_use),
                    working_copies,
                    unwatchable: unwatchable_through_gate(
                        target.emulator,
                        &target.location.path,
                        emulator_use == EmulatorUseStatus::Unknown,
                    ),
                    undoable: receipt_roots
                        .filter(|_| super::single_file_restore::restorable(target))
                        .and_then(|(receipts, backups)| {
                            receipt_through_gate(receipts, backups, &target.location.path, false)
                        }),
                    played_since: receipt_roots
                        .filter(|_| super::single_file_restore::restorable(target))
                        .and_then(|(receipts, backups)| {
                            receipt_through_gate(receipts, backups, &target.location.path, true)
                        }),
                },
            )
        })
        .collect();
    SnapshotReport {
        records,
        warnings: listing.warnings,
        pre_cheat: Vec::new(),
        pre_cheat_undo: BTreeMap::new(),
        unreadable: None,
        unreadable_saves: BTreeMap::new(),
    }
}

/// `look` at `path` through the gate of the reading check on this thread
/// (directly outside one); `None` when its drive did not answer.
fn gated<T: Send + 'static>(
    path: &std::path::Path,
    look: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    archivefs_core::bounded_paths::look(path, look).answered()
}

/// The restore receipt that can be undone (or, `played`, the one played
/// since) for the save at `save`: it hashes the save, so through the gate.
/// A drive that does not answer offers no Undo now.
fn receipt_through_gate(
    receipts: &std::path::Path,
    backups: &std::path::Path,
    save: &std::path::Path,
    played: bool,
) -> Option<Box<archivefs_core::save_snapshots::SaveRestoreReceipt>> {
    let (receipts, backups, asked) = (
        receipts.to_path_buf(),
        backups.to_path_buf(),
        save.to_path_buf(),
    );
    gated(save, move || {
        if played {
            super::single_file_restore::played_since_receipt(&receipts, &backups, &asked)
        } else {
            super::single_file_restore::undoable_receipt(&receipts, &backups, &asked)
        }
    })
    .flatten()
}

/// Whether the save's emulator is using it now: the check opens the save
/// (its lease), so in EmuWiz it is made through the reading check's gate,
/// and a drive that does not answer gives `Unknown`, which offers no change.
/// Tests keep their own observer.
fn emulator_use_through_gate(
    emulator: StateEmulator,
    path: &std::path::Path,
    observer: &dyn QuiescenceProvider,
    patience: &LeasePatience,
) -> EmulatorUseStatus {
    if cfg!(test) || archivefs_core::bounded_paths::current_gate().is_none() {
        return snapshot_emulator_use_within(emulator, path, observer, patience);
    }
    let asked = path.to_path_buf();
    archivefs_core::bounded_paths::look(path, move || {
        snapshot_emulator_use_within(
            emulator,
            &asked,
            &archivefs_core::save_snapshots::history::default_closure_observer(),
            &LeasePatience::whole_job(),
        )
    })
    .answered()
    .unwrap_or(EmulatorUseStatus::Unknown)
}

/// [`archivefs_core::save_storage_guard::unwatchable_given`] through the
/// gate of the reading check on this thread (directly outside one). Storage
/// that does not answer gives no answer here; the save is named as not
/// answering where its storage was looked at.
fn unwatchable_through_gate(
    emulator: StateEmulator,
    path: &std::path::Path,
    closure_unknown: bool,
) -> Option<archivefs_core::save_storage_guard::UnwatchableSave> {
    let asked = path.to_path_buf();
    archivefs_core::bounded_paths::look(path, move || {
        archivefs_core::save_storage_guard::unwatchable_given(emulator, &asked, closure_unknown)
    })
    .answered()
    .flatten()
}

/// Tests: lets a drive check stuck on a save named `hang-forever.srm` end.
#[cfg(test)]
pub(super) static RELEASE_HUNG_CHECK: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Worker: for each save listed only by its file name, the same storage
/// check the writers make (never on the window's thread).
pub(super) fn untied_storage(
    saves: &[(StateEmulator, PathBuf)],
    observer: &dyn QuiescenceProvider,
) -> BTreeMap<PathBuf, Option<archivefs_core::save_storage_guard::UnwatchableSave>> {
    // Tests: a drive that does not answer (bounded, so a failed test ends).
    #[cfg(test)]
    if saves.iter().any(|(_, path)| {
        path.file_name()
            .is_some_and(|name| name == "hang-forever.srm")
    }) {
        for _ in 0..3000 {
            if RELEASE_HUNG_CHECK.load(std::sync::atomic::Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    let patience = LeasePatience::whole_job();
    saves
        .iter()
        .map(|(emulator, path)| {
            let emulator_use = emulator_use_through_gate(*emulator, path, observer, &patience);
            (
                path.clone(),
                unwatchable_through_gate(
                    *emulator,
                    path,
                    emulator_use == EmulatorUseStatus::Unknown,
                ),
            )
        })
        .collect()
}

/// Worker: re-observe closure now, then make one snapshot with the reviewed
/// Core copy. The live save is only read.
pub(super) fn create(
    root: &std::path::Path,
    target: &SnapshotTarget,
    observer: &dyn QuiescenceProvider,
) -> Result<String, String> {
    // A backup first looks afresh, with a time limit, at the save's drive.
    archivefs_core::bounded_paths::refuse_unless_answering(&target.location.path)?;
    archivefs_core::bounded_paths::refuse_unless_answering(root)?;
    let mut location = target.location.clone();
    if location.artifact_type == SaveArtifactType::Other
        && std::fs::symlink_metadata(&location.path).is_ok_and(|metadata| metadata.is_dir())
    {
        location.artifact_type = if target.emulator == StateEmulator::Ppsspp {
            SaveArtifactType::PspSavedata
        } else {
            SaveArtifactType::SaveDirectory
        };
    }
    let available_space_bytes =
        nearest_existing_directory(root).and_then(|dir| FilesystemSpace.available_bytes(&dir).ok());
    archivefs_core::save_snapshots::history::create_snapshot_observed_or_checked_copy(
        target.emulator,
        SaveSnapshotRequest {
        location,
        game_identity: recorded_identity(target),
        platform: Some(target.platform.clone()),
        storage_root: root.to_path_buf(),
        available_space_bytes,
        snapshot_id: None,
        now_unix_seconds: None,
            // Decided (under a card lease where possible) by Core.
            emulator_use: EmulatorUseStatus::Unknown,
        },
        observer,
    )
    .map(|snapshot| snapshot.manifest.snapshot_id)
    .map_err(|error| match error {
        SaveSnapshotError::EmulatorRunning => {
            "The emulator is running. Close it, then try again. Nothing was copied.".to_string()
        }
        SaveSnapshotError::CardInUse => "This save is in use. Another application may have it open. Close applications accessing it and try again. Nothing was copied.".to_string(),
        SaveSnapshotError::EmulatorUseUnknown => "EmuWiz could not confirm the emulator is closed, so nothing was copied.".to_string(),
        SaveSnapshotError::SourceChanged(_)
            if archivefs_core::save_storage_guard::on_unwatchable_storage(&target.location.path) =>
        {
            "The save changed while EmuWiz was reading it, so no snapshot was kept. The game may be saving; try again when it isn't.".to_string()
        }
        SaveSnapshotError::SourceChanged(_) => "The save changed while it was being copied. Nothing was kept; close the emulator and try again.".to_string(),
        SaveSnapshotError::InsufficientSpace { .. } => "There is not enough free space for this snapshot. Nothing was copied.".to_string(),
        other => format!("The snapshot was not created. Your save was not changed. ({other})"),
    })
}

/// What the catalogue already records about this game, for finding its
/// backups taken before cheats without reading the game file.
pub(super) fn pre_cheat_key(
    game: &Game,
) -> Option<archivefs_core::save_library::pre_cheat::CataloguedGame> {
    use archivefs_core::game_identity::IdentityKind;
    let verified_sha256 = if game.inspection_incomplete {
        None
    } else {
        game.archive
            .identity_report
            .as_ref()
            .and_then(|report| {
                report.evidence.iter().find(|e| {
                    e.kind == IdentityKind::LooseRomSha256 && e.status == IdentityStatus::Verified
                })
            })
            .and_then(|e| e.value.clone())
    };
    Some(archivefs_core::save_library::pre_cheat::CataloguedGame {
        content: game.archive.absolute_path.clone(),
        platform: game.archive.platform.clone(),
        verified_sha256,
    })
}

/// Worker: the backups taken before cheats for `game` that are not already
/// listed under one of `targets` (a live save shows its own). Reads no game
/// file.
pub(super) fn pre_cheat_backups(
    root: &std::path::Path,
    game: &archivefs_core::save_library::pre_cheat::CataloguedGame,
    targets: &[SnapshotTarget],
) -> Vec<(
    archivefs_core::save_snapshots::SaveSnapshot,
    archivefs_core::save_library::pre_cheat::BackupMatch,
)> {
    archivefs_core::save_library::pre_cheat::backups_for_catalogued_game(root, game)
        .into_iter()
        .filter(|(s, _)| {
            !targets
                .iter()
                .any(|t| t.location.path == s.manifest.original_save_path)
        })
        .collect()
}

/// Worker: the still-undoable restore receipt for each save that `backups`
/// were kept from, read from the restore journal (`receipt_roots` are the
/// receipt and backup folders), as for the live saves above.
pub(super) fn pre_cheat_undo(
    backups: &[(
        archivefs_core::save_snapshots::SaveSnapshot,
        archivefs_core::save_library::pre_cheat::BackupMatch,
    )],
    receipt_roots: Option<(&std::path::Path, &std::path::Path)>,
) -> BTreeMap<PathBuf, Box<archivefs_core::save_snapshots::SaveRestoreReceipt>> {
    let Some((receipts, backup_root)) = receipt_roots else {
        return BTreeMap::new();
    };
    let mut undo = BTreeMap::new();
    for (snapshot, _) in backups {
        let path = &snapshot.manifest.original_save_path;
        if undo.contains_key(path) {
            continue;
        }
        if let Some(receipt) =
            super::single_file_restore::undoable_receipt(receipts, backup_root, path)
        {
            undo.insert(path.clone(), receipt);
        }
    }
    undo
}

/// The restore target for a backup taken before cheats: the place and game
/// it was kept for, with its current owner unproved.
/// The target for an existing RetroArch save state listed under `game` only
/// by its file name (owner 2026-12-02). It carries NO game identity, so its
/// backups record none: the file-name match stays a hint, kept only in the
/// person's separate, correctable choices and recomputed from names. Such a
/// backup can never reach the Verified tier (that needs a verified game key
/// in the backup), so every restore of it is Try restore, with the
/// unproved-owner confirm, a verified backup first and Undo.
pub(super) fn filename_target(record: &PersistentStateRecord, game: &Game) -> SnapshotTarget {
    SnapshotTarget {
        location: save_location(
            record,
            if record.state_type == PersistentStateType::SaveState {
                SaveArtifactType::SaveState
            } else {
                // A battery save matched by name: never guessed as SRAM.
                SaveArtifactType::Other
            },
        ),
        emulator: record.emulator,
        game_identity: String::new(),
        platform: game.platform.clone(),
        owner_unproven: true,
    }
}

/// The identity a snapshot of `target` records: none for a file-name match
/// (see [`filename_target`]). The one place this is decided.
pub(super) fn recorded_identity(target: &SnapshotTarget) -> Option<String> {
    (!target.game_identity.is_empty()).then(|| target.game_identity.clone())
}

pub(super) fn backup_target(
    snapshot: &archivefs_core::save_snapshots::SaveSnapshot,
) -> SnapshotTarget {
    // A Snes9x save kept by a save choice is restored under Snes9x's
    // closure check; every other backup here is RetroArch's, taken before
    // cheats.
    let snes9x = snapshot
        .manifest
        .emulator
        .as_deref()
        .is_some_and(|e| e.eq_ignore_ascii_case(StateEmulator::Snes9x.as_str()));
    SnapshotTarget {
        location: archivefs_core::save_library::pre_cheat::backup_location(snapshot),
        emulator: if snes9x {
            StateEmulator::Snes9x
        } else {
            StateEmulator::RetroArch
        },
        game_identity: snapshot.manifest.game_identity.clone().unwrap_or_default(),
        platform: snapshot.manifest.platform.clone().unwrap_or_default(),
        owner_unproven: true,
    }
}

/// "Backups taken before cheats" on a game page: each can be restored to the
/// place it was kept from, with the unproved-owner warning and confirm.
pub(super) fn show_pre_cheat_backups(ui: &mut egui::Ui, app: &mut App) {
    if let Some(waiting) = waiting_for_another_games_read(&app.saves_states.snapshots) {
        ui.add_space(theme::SPACE_XS);
        ui.colored_label(theme::WARNING, waiting);
        if own_list_being_read(&app.saves_states.snapshots) && ui.button("Try again").clicked() {
            read_again_now(app);
        }
    }
    if let Some(problem) = app.saves_states.snapshots.history_problem.clone() {
        ui.add_space(theme::SPACE_XS);
        ui.colored_label(
            theme::WARNING,
            format!(
                "This game's earlier saves and backups could not be read: {problem}. Nothing is listed until they can be read, so nothing of another game can be restored here. Press Try again to read them again. Nothing was changed."
            ),
        );
        if ui.button("Try again").clicked() {
            history_try_again(app);
        }
        return;
    }
    let Some((backups, undo)) = app
        .saves_states
        .snapshots
        .report
        .as_ref()
        .map(|report| (report.pre_cheat.clone(), report.pre_cheat_undo.clone()))
        .filter(|(backups, _)| !backups.is_empty())
    else {
        return;
    };
    ui.add_space(theme::SPACE_XS);
    if backups.iter().all(|(snapshot, _)| is_pre_cheat(snapshot)) {
        ui.label(egui::RichText::new("Backups taken before cheats").strong());
        ui.weak("Kept just before Play with cheats. The save has changed since, so it is not listed as this game's save above.");
    } else {
        ui.label(egui::RichText::new("Earlier saves EmuWiz kept").strong());
        ui.weak("Snapshots of this game's save, and saves kept before Play with cheats or before a save of yours replaced EmuWiz's. The save may have changed since, so it is not listed above. Each can be put back, with Undo.");
    }
    use archivefs_core::save_library::pre_cheat::BackupMatch;
    let busy = app.saves_states.snapshots.history_job.is_some()
        || app.saves_states.single_file.job.is_some();
    let mut chosen = None;
    let mut undo_chosen = None;
    let mut undo_offered = std::collections::BTreeSet::new();
    for (snapshot, matched) in &backups {
        ui.push_id(&snapshot.storage_path, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(format!(
                    "{} · {}",
                    format_unix_seconds(snapshot.manifest.snapshot_unix_seconds),
                    snapshot.manifest.original_save_path.display()
                ));
                match matched {
                    BackupMatch::Verified => {
                        ui.weak("Kept for this game");
                    }
                    BackupMatch::ByFileName => {
                        ui.colored_label(
                            theme::WARNING,
                            "Matched by file name: not verified as this game's",
                        );
                    }
                }
                let restore = if is_pre_cheat(snapshot) {
                    "Restore pre-cheat save…"
                } else {
                    "Restore this kept save…"
                };
                if ui
                    .add_enabled(!busy, egui::Button::new(restore))
                    .clicked()
                {
                    chosen = Some(snapshot.clone());
                }
            });
            let path = &snapshot.manifest.original_save_path;
            let idle = matches!(
                app.saves_states.single_file.flow,
                super::single_file_restore::Flow::Idle
            );
            if idle
                && undo_offered.insert(path.clone())
                && let Some(receipt) = undo.get(path)
                && ui
                    .add_enabled(!busy, egui::Button::new("Undo last restore"))
                    .on_hover_text("Puts back the save you had before the last EmuWiz restore, if the file has not changed since.")
                    .clicked()
            {
                undo_chosen = Some((receipt.clone(), backup_target(snapshot)));
            }
            super::single_file_restore::show_flow(ui, app, path);
        });
    }
    if let Some((receipt, target)) = undo_chosen
        && list_is_for_shown_game(app)
    {
        let job = super::single_file_restore::for_shown_game(
            app,
            super::single_file_restore::Job::Undo {
                receipt,
                target: Box::new(target),
            },
        );
        app.start_single_file_restore("Undoing a save restore", job);
    }
    if let Some(snapshot) = chosen
        && list_is_for_shown_game(app)
    {
        let target = backup_target(&snapshot);
        super::single_file_restore::begin_preview(app, snapshot, target);
    }
}

/// The page shows this game now (always, also while a list from before is
/// on screen and nothing is read): another game's list, and any
/// confirmation opened on its page, go at once, and the game shown is
/// remembered for the worker's check.
pub(super) fn page_shows(
    app: &mut App,
    game_id: i64,
    targets: &[SnapshotTarget],
    game_content: Option<&archivefs_core::save_library::pre_cheat::CataloguedGame>,
) {
    let key = (game_id, app.saves_states.generation);
    if app.saves_states.snapshots.wanted != Some(key) {
        if app.saves_states.single_file.job.is_none() {
            app.saves_states.single_file.flow = super::single_file_restore::Flow::Idle;
        }
        let panel = &mut app.saves_states.snapshots;
        panel.wanted = Some(key);
        panel.report = None;
        panel.report_for = None;
        panel.history_problem = None;
        // Never the previous game, even if this one cannot be told below.
        panel.shown = None;
    }
    let dirs = app.saves_states.single_file.dirs();
    let panel = &mut app.saves_states.snapshots;
    if let Some(root) = panel.root() {
        panel.shown = Some(super::single_file_restore::ShownGame {
            root,
            targets: targets.to_vec(),
            game_content: game_content.cloned(),
            dirs,
        });
    }
}

/// The Saves page is drawn in screen pass `pass`. Opened again after it
/// was away (another page, a game played, a drive taken away meanwhile):
/// the list read before is dropped and read afresh, and nothing is offered
/// until that answer is there. A read still running is left to end; its
/// answer is kept only if it is still for the game shown.
pub(super) fn page_drawn(app: &mut App, pass: u64) {
    let panel = &mut app.saves_states.snapshots;
    let returned = panel
        .drawn_in
        .is_some_and(|last| pass != last && pass != last.wrapping_add(1));
    panel.drawn_in = Some(pass);
    drop_list_of_slow_own_read(app);
    let panel = &mut app.saves_states.snapshots;
    if returned {
        panel.report = None;
        panel.report_for = None;
        panel.history_problem = None;
        panel.loaded_for = None;
    }
}

/// Called after the selected game's records are known. Starts a read-only
/// history check when the report is missing or belongs to another game or
/// inventory generation.
pub(super) fn ensure_history(
    app: &mut App,
    game_id: i64,
    targets: Vec<SnapshotTarget>,
    game_content: Option<archivefs_core::save_library::pre_cheat::CataloguedGame>,
) {
    page_shows(app, game_id, &targets, game_content.as_ref());
    let key = (game_id, app.saves_states.generation);
    let panel = &mut app.saves_states.snapshots;
    if panel.history_job.is_some() || panel.create_job.is_some() || panel.loaded_for == Some(key) {
        return;
    }
    let Some(root) = panel.root() else {
        return;
    };
    panel.loaded_for = Some(key);
    // A list read for another game (or inventory) goes at once. This game's
    // own list stays while it is read again after a step of its own (the
    // preview and the result are shown in it); the worker checks every step
    // against a fresh read anyway. Returning to the page drops it
    // ([`page_drawn`]).
    if panel.report_for != Some(key) {
        panel.report = None;
        panel.report_for = None;
    }
    panel.history_problem = None;
    if targets.is_empty() && game_content.is_none() {
        panel.report = Some(SnapshotReport::default());
        panel.report_for = Some(key);
        return;
    }
    app.start_snapshot_history(root, targets, game_content, key);
}

/// A history result (or failure) for job `id`: kept only when it is for the
/// game shown now; otherwise discarded and the shown game read afresh.
pub(super) fn history_received(
    app: &mut App,
    id: u64,
    result: Result<(SnapshotReport, u64), String>,
) {
    let generation = app.saves_states.generation;
    let panel = &mut app.saves_states.snapshots;
    if panel.history_job != Some(id) {
        return;
    }
    panel.history_job = None;
    let for_key = panel.history_for.take();
    let current = for_key.is_some() && for_key == panel.wanted;
    // A read that found this game's places unreadable is a failed read.
    let result = match result {
        Ok((report, _)) if report.unreadable.is_some() => {
            Err(report.unreadable.unwrap_or_default())
        }
        other => other,
    };
    match result {
        Ok((report, of_generation)) if current && of_generation == generation => {
            panel.report = Some(report);
            panel.report_for = for_key;
            panel.history_problem = None;
        }
        Err(why) if current => {
            panel.report = None;
            panel.report_for = None;
            panel.history_problem = Some(why);
        }
        // For a game no longer shown, or an older inventory: never listed;
        // the game shown is read next.
        _ => panel.loaded_for = None,
    }
}

/// How long a history read may take before the page says it is waiting.
pub(super) const HISTORY_PATIENCE: std::time::Duration = std::time::Duration::from_secs(5);

/// While the read of the game shown BEFORE still runs (a drive that does
/// not answer), this game's read waits for it: after a while the page says
/// so instead of "Checking" for ever. Nothing of that other game is listed.
pub(super) fn waiting_for_another_games_read(panel: &SnapshotPanelState) -> Option<&'static str> {
    if panel.history_job.is_none()
        || !panel
            .history_started
            .is_some_and(|started| started.elapsed() >= HISTORY_PATIENCE)
    {
        return None;
    }
    Some(if panel.history_for != panel.wanted {
        "EmuWiz is still waiting for the saves of the game shown before: their drive is not answering. This game's saves are read as soon as that ends. Nothing of that game is listed here, and nothing was changed."
    } else {
        "This game's saves are taking unusually long to read: the drive they are on may not be answering. Nothing is listed until the read ends, so nothing can be restored by mistake, and nothing was changed."
    })
}

/// Try again after a failed read: nothing listed until it succeeds.
pub(super) fn history_try_again(app: &mut App) {
    let panel = &mut app.saves_states.snapshots;
    panel.history_problem = None;
    panel.report = None;
    panel.report_for = None;
    panel.loaded_for = None;
}

/// The sentence beside steps that wait for this game's list to be read again.
pub(super) const READ_AGAIN_WAIT: &str =
    "Your saves are being read again; this is offered again when that ends. Nothing was changed.";

/// The game shown has its own list being read again (after one of its own
/// steps, or on returning to the page). Until that answer is there no new
/// Restore or Undo starts; one already running goes on.
pub(super) fn own_list_being_read(panel: &SnapshotPanelState) -> bool {
    panel.history_job.is_some() && panel.history_for.is_some() && panel.history_for == panel.wanted
}

/// The game shown's own read has taken longer than [`HISTORY_PATIENCE`]: its
/// list goes (nothing offered from it), the page names the slow read and
/// offers Try again ([`read_again_now`]).
pub(super) fn drop_list_of_slow_own_read(app: &mut App) {
    let panel = &mut app.saves_states.snapshots;
    let slow = own_list_being_read(panel)
        && panel
            .history_started
            .is_some_and(|started| started.elapsed() >= HISTORY_PATIENCE);
    if slow {
        panel.report = None;
        panel.report_for = None;
    }
}

/// Try again for a read that has not ended: it is set aside (its answer, if
/// it ever comes, is not listed) and a fresh one is started for the game shown.
pub(super) fn read_again_now(app: &mut App) {
    let panel = &mut app.saves_states.snapshots;
    panel.history_job = None;
    panel.history_for = None;
    panel.history_started = None;
    panel.report = None;
    panel.report_for = None;
    panel.history_problem = None;
    panel.loaded_for = None;
}

/// Directly before a Restore or Undo from this page: the listed backups
/// must have been read for the game shown now. Otherwise nothing starts and
/// the page says so.
pub(super) fn list_is_for_shown_game(app: &mut App) -> bool {
    let panel = &mut app.saves_states.snapshots;
    // Its buttons are off with the reason beside them while it is read
    // again; a press that still arrives starts nothing.
    if own_list_being_read(panel) {
        return false;
    }
    let ok =
        panel.report.is_some() && panel.report_for.is_some() && panel.report_for == panel.wanted;
    if !ok {
        panel.report = None;
        panel.report_for = None;
        panel.loaded_for = None;
        panel.feedback = Some((
            false,
            "That list of backups was not read for the game shown now, so nothing was restored or undone. It is being read again for this game.".into(),
        ));
    }
    ok
}

/// Starts the drive check of `game_id`'s untied battery saves when it is
/// missing or belongs to another game or inventory generation.
pub(super) fn ensure_untied(app: &mut App, game_id: i64, saves: Vec<(StateEmulator, PathBuf)>) {
    let key = (game_id, app.saves_states.generation);
    let untied = &mut app.saves_states.snapshots.untied;
    if untied.for_key == Some(key) {
        return;
    }
    untied.for_key = Some(key);
    untied.checked.clear();
    untied.job = None;
    if !saves.is_empty() {
        app.start_untied_check(saves, key);
    }
}

/// The finished check, if it is still for the page shown.
pub(super) fn untied_received(
    app: &mut App,
    id: u64,
    key: (i64, u64),
    checked: BTreeMap<PathBuf, Option<archivefs_core::save_storage_guard::UnwatchableSave>>,
) {
    let untied = &mut app.saves_states.snapshots.untied;
    if untied.job == Some(id) {
        untied.job = None;
    }
    if untied.for_key == Some(key) {
        untied.checked = checked;
    }
}

/// The Snapshots section shown under one record on a game page.
pub(super) fn show(
    ui: &mut egui::Ui,
    app: &mut App,
    record: &PersistentStateRecord,
    target: Result<&SnapshotTarget, &'static str>,
) {
    ui.add_space(theme::SPACE_XS);
    ui.label(egui::RichText::new(section_title(record.state_type)).strong());
    let target = match target {
        Ok(target) => target,
        Err(reason) => {
            tip(
                ui,
                "save_snapshot_unavailable",
                GuidanceCategory::Explain,
                reason,
            );
            return;
        }
    };
    let panel = &app.saves_states.snapshots;
    if panel.root.is_none() && panel.root_resolved {
        tip(
            ui,
            "save_snapshot_root_missing",
            GuidanceCategory::Warning,
            "EmuWiz could not find its local data folder, so snapshots cannot be listed or created.",
        );
        return;
    }
    let busy = panel.history_job.is_some() || panel.create_job.is_some();
    let record_snapshots = panel
        .report
        .as_ref()
        .and_then(|report| report.records.get(&record.path));
    let Some(record_snapshots) = record_snapshots else {
        if let Some(why) = panel
            .report
            .as_ref()
            .and_then(|report| report.unreadable_saves.get(&record.path))
            .cloned()
        {
            ui.colored_label(
                theme::WARNING,
                format!(
                    "This save's earlier saves and backups could not be read: {why}. Nothing of this save is offered until they can be read; the game's other saves are not affected. Nothing was changed."
                ),
            );
            if ui
                .button("Look for saves again")
                .on_hover_text("Reads this computer's save places again, then this list.")
                .clicked()
            {
                history_try_again(app);
                if !app.saves_states.loading {
                    app.start_saves_inventory();
                }
            }
            return;
        }
        if panel.history_problem.is_some() {
            ui.weak("Snapshots could not be read; see the note above.");
            return;
        }
        ui.weak(if busy {
            "Checking snapshots…"
        } else {
            "Snapshots have not been checked yet."
        });
        return;
    };
    if record_snapshots.entries.is_empty() {
        ui.weak("No snapshots of this save yet.");
    }
    let restorable = super::single_file_restore::restorable(target);
    let unwatchable = record_snapshots.unwatchable.clone();
    let blocked = unwatchable.as_ref().map(|reason| reason.sentence());
    let restore_busy = busy || app.saves_states.single_file.job.is_some();
    let copies = record_snapshots.working_copies.clone();
    // Both kinds are named only when this save has a checked copy.
    let kinds = record_snapshots
        .entries
        .iter()
        .any(|entry| entry.snapshot.manifest.made_while_unsure);
    let mut preview = None;
    let mut preview_into_copy = None;
    for entry in &record_snapshots.entries {
        let restore = restorable.then_some(!restore_busy);
        let into_copy = (restorable && !copies.is_empty()).then_some(!restore_busy);
        let (original, copy) = ui
            .push_id(&entry.snapshot.storage_path, |ui| {
                history_row(ui, entry, restore, blocked, into_copy, kinds)
            })
            .inner;
        if original {
            preview = Some(entry.snapshot.clone());
        }
        if copy {
            preview_into_copy = Some(entry.snapshot.clone());
        }
    }
    let undoable = record_snapshots.undoable.clone();
    let played_since = record_snapshots.played_since.clone();
    let emulator_use = record_snapshots.emulator_use;
    // On a drive EmuWiz cannot watch, a checked copy can still be kept
    // (owner 2026-12-22): read twice, marked, never a way to restore there.
    let create_allowed =
        !busy && (emulator_use == Some(EmulatorUseStatus::NotDetected) || unwatchable.is_some());
    let mut start = false;
    ui.horizontal_wrapped(|ui| {
        start = ui
            .add_enabled(create_allowed, egui::Button::new("Create snapshot"))
            .on_hover_text(if unwatchable.is_some() {
                archivefs_core::save_snapshots::CHECKED_COPY_HOVER
            } else {
                "Copies this save into EmuWiz's local snapshot folder and verifies it. Your save is only read."
            })
            .on_disabled_hover_text(closure_message(target.emulator, emulator_use))
            .clicked();
        if !restorable {
            ui.add_enabled(false, egui::Button::new("Restore"))
                .on_disabled_hover_text(restore_unavailable(record.state_type));
        }
    });
    if restorable {
        // The game was played since the restore this page still shows as
        // just done: its plain Undo would only refuse, so it and its
        // "restored" message give way to the explained Undo.
        if undoable.is_none()
            && played_since.is_some()
            && matches!(
                &app.saves_states.single_file.flow,
                super::single_file_restore::Flow::Done { target: done, undone: false, .. }
                    if done.location.path == target.location.path
            )
        {
            app.saves_states.single_file.flow = super::single_file_restore::Flow::Idle;
            app.saves_states.single_file.feedback = None;
        }
        let idle = matches!(
            app.saves_states.single_file.flow,
            super::single_file_restore::Flow::Idle
        );
        if idle
            && undoable.is_none()
            && let Some(receipt) = played_since
            && ui
                .add_enabled(!restore_busy && blocked.is_none(), egui::Button::new("Undo last restore…"))
                .on_disabled_hover_text_if(blocked)
                .on_hover_text("You have played this game since the last EmuWiz restore. This shows what would be replaced, and keeps your newer progress in a verified backup first.")
                .clicked()
        {
            app.saves_states.single_file.flow =
                super::single_file_restore::Flow::ConfirmNewer {
                    receipt,
                    target: Box::new(target.clone()),
                };
        } else if idle
            && let Some(receipt) = undoable
            && ui
                .add_enabled(!restore_busy && blocked.is_none(), egui::Button::new("Undo last restore"))
                .on_disabled_hover_text_if(blocked)
                .on_hover_text("Puts back the save you had before the last EmuWiz restore, if the file has not changed since.")
                .clicked()
        {
            let job = super::single_file_restore::for_shown_game(
                app,
                super::single_file_restore::Job::Undo {
                    receipt,
                    target: Box::new(target.clone()),
                },
            );
            app.start_single_file_restore("Undoing a save restore", job);
        }
        super::single_file_restore::show_flow(ui, app, &target.location.path);
    }
    if let Some(snapshot) = preview
        && blocked.is_none()
        && list_is_for_shown_game(app)
    {
        super::single_file_restore::begin_preview(app, snapshot, target.clone());
    }
    if let Some(copy) = copies.first() {
        working_copy_section(ui, app, target, copy, copies.len() - 1, restore_busy);
        if let Some(snapshot) = preview_into_copy
            && list_is_for_shown_game(app)
        {
            super::single_file_restore::begin_preview_into(
                app,
                snapshot,
                copy_target(target, &copy.copy),
                Some(Box::new(copy.copy.clone())),
            );
        }
    }
    if let Some(reason) = &unwatchable {
        kept_copies_note(
            ui,
            app.saves_states
                .snapshots
                .root
                .as_deref()
                .map(archivefs_core::save_snapshots::checked_copy_root_beside)
                .as_deref(),
        );
        unwatchable_notice(
            ui,
            app,
            reason,
            &target.location.path,
            // A save listed only by its file name is never treated as certain.
            target.owner_unproven,
        );
    } else if !create_allowed && !busy {
        tip(
            ui,
            "save_snapshot_closure",
            GuidanceCategory::WhyBlocked,
            closure_message(target.emulator, emulator_use),
        );
    }
    if start && let Some(root) = app.saves_states.snapshots.root.clone() {
        app.start_snapshot_create(root, target.clone(), unwatchable.is_some());
    }
}

/// Why Restore is disabled on a game page, by save type.
pub(super) fn restore_unavailable(state_type: PersistentStateType) -> &'static str {
    match state_type {
        PersistentStateType::SaveState => super::card_restore::SAVESTATE_RESTORE_UNSUPPORTED,
        PersistentStateType::MemoryCard => super::card_restore::CARD_RESTORE_WHERE,
        _ => RESTORE_UNAVAILABLE,
    }
}

fn section_title(state_type: PersistentStateType) -> &'static str {
    match state_type {
        PersistentStateType::MemoryCard => "Memory card snapshots",
        PersistentStateType::SaveState => "Savestate snapshots",
        _ => "Save snapshots",
    }
}

pub(super) fn closure_message(
    emulator: StateEmulator,
    observed: Option<EmulatorUseStatus>,
) -> &'static str {
    if !snapshot_closure_supported(emulator) {
        return "EmuWiz cannot yet confirm this emulator is closed, so snapshots of its saves are not offered. You can still review existing snapshots and your save here.";
    }
    match observed {
        Some(EmulatorUseStatus::NotDetected) => {
            "No running emulator was detected. A snapshot only reads your save."
        }
        Some(EmulatorUseStatus::Running) => {
            "The emulator is running. Close it, then refresh save locations."
        }
        Some(EmulatorUseStatus::CardInUse) => {
            "This save is in use. Another application may have it open. Close applications accessing it, then refresh save locations."
        }
        Some(EmulatorUseStatus::Unknown) | None => {
            "EmuWiz could not check every running program, so it cannot confirm the emulator is closed. Nothing will be copied until it can."
        }
    }
}

/// One snapshot. `restore` is `Some(enabled)` when this save type has a
/// reviewed restore; the return value is whether Restore was clicked.
/// Why this save cannot be changed where it is, what to do instead, and the
/// copy to this computer.
/// That checked copies stay until removed by hand, and where they are.
pub(super) fn kept_copies_note(ui: &mut egui::Ui, folder: Option<&std::path::Path>) {
    ui.weak(archivefs_core::save_snapshots::CHECKED_COPIES_KEPT);
    if let Some(folder) = folder {
        ui.horizontal_wrapped(|ui| {
            ui.weak("Checked copies folder:");
            ui.add(
                egui::Label::new(egui::RichText::new(folder.display().to_string()).monospace())
                    .selectable(true),
            );
        });
    }
}

pub(super) fn unwatchable_notice(
    ui: &mut egui::Ui,
    app: &mut super::App,
    reason: &archivefs_core::save_storage_guard::UnwatchableSave,
    original: &std::path::Path,
    untied: bool,
) {
    use archivefs_core::save_storage_guard::{COPY_IS_SEPARATE, NOT_SURE_WHOSE};
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.label(egui::RichText::new(reason.sentence()).color(theme::warning(ui)));
        if untied {
            ui.label(NOT_SURE_WHOSE);
        }
        if let Some(why) = reason.cannot_copy {
            ui.label(why);
            ui.collapsing("Advanced details", |ui| ui.label(reason.advanced()));
            return;
        }
        let slot = egui::Id::new(("save_local_copy_pick", original));
        let copy = &app.saves_states.snapshots.local_copy;
        let running = copy.job.is_some();
        let start = ui
            .add_enabled(!running, egui::Button::new("Copy this save to this computer…"))
            .on_hover_text(if untied {
                "Reads the save here and makes a checked copy in a folder you choose on this computer. The save here is not changed. The copy is not kept as this game's save or backup.".to_string()
            } else {
                format!(
                    "Reads the save here and makes a checked copy in a folder you choose on this computer. The save here is not changed. {COPY_IS_SEPARATE}"
                )
            })
            .clicked();
        if start {
            crate::ui::picker::request(
                ui.ctx(),
                slot,
                crate::ui::picker::PickRequest::folder(
                    "Choose a folder on this computer for the copy",
                ),
            );
        }
        if let Some(folder) = crate::ui::picker::take(ui.ctx(), slot) {
            app.start_save_local_copy(original.to_path_buf(), folder, !untied);
        }
        let copy = &app.saves_states.snapshots.local_copy;
        if copy.original.as_deref() == Some(original) {
            if copy.job.is_some() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Copying the save and checking the copy…");
                });
            }
            let mut open = None;
            match &copy.result {
                Some(Ok(done)) if copy.untied => {
                    ui.label(
                        egui::RichText::new(done.untied_summary(original))
                            .color(theme::success(ui)),
                    );
                    if ui
                        .button("Open folder")
                        .on_hover_text("Opens the folder that holds the copy.")
                        .clicked()
                    {
                        open = Some(done.path.clone());
                    }
                }
                Some(Ok(done)) => {
                    ui.label(
                        egui::RichText::new(done.summary(original)).color(theme::success(ui)),
                    );
                }
                Some(Err(stopped)) => {
                    ui.label(egui::RichText::new(stopped.to_string()).color(theme::warning(ui)));
                }
                None => {}
            }
            if let Some(copy) = open {
                let job = app.activity.queue(
                    "Opening the folder with the copy",
                    super::Route::Section(super::Section::Saves),
                    false,
                );
                app.send(job, super::backend::Command::OpenFolder(copy));
            }
        }
        let copy = &app.saves_states.snapshots.local_copy;
        ui.collapsing("Advanced details", |ui| {
            ui.label(reason.advanced());
            if let Some(Ok(done)) = &copy.result
                && copy.original.as_deref() == Some(original)
            {
                ui.label(format!("Copy SHA-256: {} ({} bytes)", done.sha256, done.bytes));
            }
        });
    });
}

/// A battery save listed under the game only by its file name: no snapshot
/// panel. On a network or special drive, the shared notice and the copy to
/// this computer, claiming no owner; elsewhere, how backups can start.
pub(super) fn show_untied(ui: &mut egui::Ui, app: &mut App, record: &PersistentStateRecord) {
    use archivefs_core::save_storage_guard::{
        BACKUPS_START_WHEN_TRACKED, BACKUPS_START_WHEN_TRACKED_SOME_KEPT,
    };
    ui.add_space(theme::SPACE_XS);
    ui.label(egui::RichText::new(section_title(record.state_type)).strong());
    let panel = &app.saves_states.snapshots;
    let checking = panel.untied.job.is_some();
    // Backups taken before Play with cheats may be listed for it already.
    let some_kept = panel.report.as_ref().is_some_and(|report| {
        report
            .pre_cheat
            .iter()
            .any(|(snapshot, _)| snapshot.manifest.original_save_path == record.path)
    });
    match panel.untied.checked.get(&record.path).cloned() {
        Some(Some(reason)) => unwatchable_notice(ui, app, &reason, &record.path, true),
        // An ordinary drive: how backups can start.
        Some(None) => {
            ui.weak(if some_kept {
                BACKUPS_START_WHEN_TRACKED_SOME_KEPT
            } else {
                BACKUPS_START_WHEN_TRACKED
            });
        }
        // No answer: nothing is said about the drive or its backups.
        None if checking => {
            ui.weak("Checking this save\u{2026}");
        }
        None => {}
    }
}
/// A finished copy: kept for the page, and the line for Activity.
pub(super) fn local_copy_received(
    app: &mut super::App,
    id: u64,
    original: PathBuf,
    result: Result<
        archivefs_core::save_storage_guard::LocalCopy,
        archivefs_core::save_storage_guard::CopyStopped,
    >,
) -> (String, bool) {
    let copy = &mut app.saves_states.snapshots.local_copy;
    if copy.job == Some(id) {
        copy.job = None;
    }
    let message = match &result {
        Ok(done) if copy.untied => done.untied_summary(&original),
        Ok(done) => done.summary(&original),
        Err(stopped) => stopped.to_string(),
    };
    let ok = result.is_ok();
    copy.original = Some(original);
    copy.result = Some(result);
    (message, ok)
}

/// The newest working copy of this save: what it is, that the game does not
/// use it, and what can be done with it.
fn working_copy_section(
    ui: &mut egui::Ui,
    app: &mut super::App,
    target: &SnapshotTarget,
    entry: &CopyEntry,
    older: usize,
    restore_busy: bool,
) {
    let copy = &entry.copy;
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.strong("Working copy on this computer");
        ui.label(copy.explanation());
        if older > 0 {
            ui.weak(format!(
                "{older} older working {} of this save {} kept; the newest is shown.",
                if older == 1 { "copy" } else { "copies" },
                if older == 1 { "is" } else { "are" },
            ));
        }
        let mut open = false;
        let mut undo = false;
        ui.horizontal_wrapped(|ui| {
            open = ui
                .button("Open the copy in Save Editor")
                .on_hover_text("Opens the working copy, not the save the game uses.")
                .clicked();
            if entry.undoable.is_some() {
                undo = ui
                    .add_enabled(
                        !restore_busy,
                        egui::Button::new("Undo last restore into the copy"),
                    )
                    .on_hover_text(
                        "Puts the working copy back as it was before the last restore into it.",
                    )
                    .clicked();
            }
        });
        if open {
            app.tools
                .save_editor
                .open_working_copy(ui.ctx(), copy.clone());
            app.go(super::Route::Tool(super::routes::ToolPage::SaveEditor));
        }
        if undo && let Some(receipt) = entry.undoable.clone() {
            let job = super::single_file_restore::for_shown_game(
                app,
                super::single_file_restore::Job::Undo {
                    receipt,
                    target: Box::new(copy_target(target, copy)),
                },
            );
            app.start_single_file_restore("Undoing a restore into a working copy", job);
        }
        super::single_file_restore::show_flow(ui, app, &copy.copy);
    });
}

/// Returns (restore the save, restore into the working copy) clicks.
fn history_row(
    ui: &mut egui::Ui,
    entry: &SnapshotHistoryEntry,
    restore: Option<bool>,
    blocked: Option<&str>,
    into_copy: Option<bool>,
    kinds: bool,
) -> (bool, bool) {
    let mut clicked = false;
    let mut clicked_copy = false;
    let manifest = &entry.snapshot.manifest;
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.strong(format_unix_seconds(manifest.snapshot_unix_seconds));
            let (label, tone) = match (&entry.integrity, entry.compatible()) {
                (SnapshotIntegrity::Failed(_), _) => ("Damaged", StatusTone::Warning),
                (_, false) => ("Different emulator setup", StatusTone::Warning),
                _ => ("Verified", StatusTone::Success),
            };
            status_badge(ui, label, tone);
            if is_pre_cheat(&entry.snapshot) {
                status_badge(ui, PRE_CHEAT_BADGE, StatusTone::Info);
            }
            if manifest.made_while_unsure {
                status_badge(
                    ui,
                    archivefs_core::save_snapshots::CHECKED_COPY,
                    StatusTone::Warning,
                );
            } else if kinds {
                status_badge(
                    ui,
                    archivefs_core::save_snapshots::SAFE_BACKUP,
                    StatusTone::Success,
                );
            }
        });
        if manifest.made_while_unsure {
            ui.label(
                egui::RichText::new(archivefs_core::save_snapshots::MADE_WHILE_UNSURE)
                    .color(theme::warning(ui)),
            );
        }
        ui.label(freshness_label(entry.freshness));
        if manifest.artifact_type == SaveArtifactType::SaveState {
            ui.label(egui::RichText::new(STATE_NOTE).color(theme::warning(ui)));
        }
        for conflict in &entry.compatibility_conflicts {
            ui.label(egui::RichText::new(conflict_label(conflict)).color(theme::warning(ui)));
        }
        if let SnapshotIntegrity::Failed(detail) = &entry.integrity {
            ui.label(
                egui::RichText::new(format!(
                    "This snapshot no longer matches its recorded checksums: {detail}"
                ))
                .color(theme::warning(ui)),
            );
        }
        ui.collapsing("Snapshot details", |ui| {
            ui.label(format!("Source: {}", manifest.original_save_path.display()));
            ui.label(format!(
                "Emulator: {}{}",
                manifest.emulator.as_deref().unwrap_or("not recorded"),
                manifest
                    .emulator_profile
                    .as_deref()
                    .map(|profile| format!(" · profile {profile}"))
                    .unwrap_or_default()
            ));
            ui.label(format!(
                "Provenance: {}",
                match manifest.provenance {
                    SaveProvenance::EmulatorProfile => "emulator profile location",
                    SaveProvenance::ConfiguredPath => "configured save location",
                    SaveProvenance::UserSpecified => "location you chose",
                }
            ));
            ui.label(format!(
                "{} file(s), {} bytes · stored in {}",
                manifest.artifacts.len(),
                manifest.source_size_bytes,
                entry.snapshot.storage_path.display()
            ));
        });
        if let Some(enabled) = restore {
            clicked = ui
                .add_enabled(
                    enabled && entry.compatible() && blocked.is_none(),
                    egui::Button::new(restore_button_text(&entry.snapshot)),
                )
                .on_hover_text(
                    "Shows exactly what would change. Nothing is written until you confirm.",
                )
                .on_disabled_hover_text_if(blocked)
                .clicked();
            // Said beside the button, not only in its hover (review
            // follow-up 2026-12-24); the full reason is the notice below.
            if blocked.is_some() {
                ui.weak(RESTORE_NOT_OFFERED_HERE);
            }
        }
        if let Some(enabled) = into_copy {
            clicked_copy = ui
                .add_enabled(
                    enabled && entry.compatible(),
                    egui::Button::new("Restore into the working copy…"),
                )
                .on_hover_text(
                    "Shows what would change in your working copy on this computer. The save the game uses is not touched.",
                )
                .clicked();
        }
    });
    (clicked, clicked_copy)
}

/// Shown on every kept save state: it is never hidden, and restoring it is
/// limited to the same emulator build.
pub(super) const STATE_NOTE: &str = "Save state: it loads only in the emulator build (and core) that made it. It is kept whatever happens; Preview restore says whether it can go back now, and why not.";

/// Shown on a snapshot EmuWiz kept before cheats were switched on.
pub(super) const PRE_CHEAT_BADGE: &str = "Before cheats";

/// Beside a "Preview restore…" that is off because of where the save is kept.
pub(super) const RESTORE_NOT_OFFERED_HERE: &str =
    "Restoring is not offered for a save kept here; the reason is in the note below.";

/// The restore button's words: a pre-cheat snapshot says what it brings back.
pub(super) fn restore_button_text(snapshot: &SaveSnapshot) -> &'static str {
    if is_pre_cheat(snapshot) {
        "Restore pre-cheat save…"
    } else {
        "Preview restore…"
    }
}

pub(super) fn freshness_label(freshness: SnapshotFreshness) -> &'static str {
    match freshness {
        SnapshotFreshness::MatchesCurrentSave => "Same as your current save.",
        SnapshotFreshness::CurrentSaveNewer => {
            "Older than your current save: you have played since this snapshot."
        }
        SnapshotFreshness::CurrentSaveDiffers => "Different from your current save.",
        SnapshotFreshness::CurrentSaveMissing => {
            "Your current save is missing; this snapshot still holds a copy."
        }
    }
}

fn conflict_label(conflict: &SaveRestoreConflict) -> &'static str {
    match conflict {
        SaveRestoreConflict::EmulatorMismatch => "Made with a different emulator.",
        SaveRestoreConflict::ProfileMismatch => "Made with a different emulator profile.",
        SaveRestoreConflict::SnapshotIncomplete => "This snapshot is incomplete.",
        SaveRestoreConflict::SnapshotUnreadable => "Part of this snapshot could not be read.",
        _ => "Needs review before any use.",
    }
}

pub(super) fn tip(ui: &mut egui::Ui, key: &'static str, category: GuidanceCategory, message: &str) {
    guidance::show_tip(
        ui,
        &GuidanceTip {
            key,
            category,
            mascot: MascotState::Helpful,
            message: message.to_string(),
        },
    );
}

pub(super) fn format_unix_seconds(seconds: u64) -> String {
    time::OffsetDateTime::from_unix_timestamp(seconds as i64)
        .map(|at| {
            format!(
                "{:04}-{:02}-{:02} {:02}:{:02} UTC",
                at.year(),
                u8::from(at.month()),
                at.day(),
                at.hour(),
                at.minute()
            )
        })
        .unwrap_or_else(|_| "Unknown date".into())
}
