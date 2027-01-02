//! GUI-v2 History & Undo: what EmuWiz did, in plain words.
//!
//! Three things stay strictly apart:
//!
//! - **Current state** belongs in the workflow that owns it. Nothing here says
//!   a file is healthy or broken *now*.
//! - **History** records what happened. A historical success is never proof
//!   that today's files are fine, and a historical failure is never a current
//!   blocker.
//! - **Undo** is a new, explicit operation that uses an existing receipt. This
//!   module adds no undo engine: the executing path is the existing backend
//!   (duplicate-quarantine undo in place; every other family hands off to the
//!   workflow that owns its rollback).
//!
//! The model ([`HistoryEntry`]) is built from the existing journal records
//! without touching the filesystem, so painting is cheap and pure. The only
//! filesystem reads are the read-only, bounded undo-safety check
//! ([`check_undo_safety`]), which runs when the person presses "Preview undo",
//! never during paint, and never mutates anything.

use archivefs_core::dat::rom_organisation::playlist_follow::{
    self, FollowKind, PlaylistEvent, PlaylistRecord, Target,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use archivefs_core::dat::rename_apply::model::{
    EntryState, ObjectIdentity, ObjectKind, RenameTransaction, TransactionEntry,
    TransactionOperation, TransactionState,
};
use eframe::egui::{self, RichText};

use super::backend::DuplicateRepairRecord;
use super::library::Library;
use super::routes::{Route, Section};

/// Until the rename history has answered once (it is read after the
/// library, so a slow drive never holds the games back), History says so
/// and offers no Undo from it.
pub(super) const CHECKING_RENAME_HISTORY: &str =
    "Checking rename history\u{2026} Undo for renames is offered once it has been checked.";

/// The rename history could not be read: said with the reason, no Undo for
/// renames is offered from it.
pub(super) const RENAME_HISTORY_NOT_READ: &str =
    "The rename history could not be read, so Undo for renames is not offered.";

/// Entries examined per transaction for target/game evidence and for the
/// preview's safety check. Larger receipts say how many were not examined.
pub(super) const MAX_EVIDENCE_ENTRIES: usize = 200;
/// Rows painted before "Show more". Presentation only.
pub(super) const PAGE_SIZE: usize = 50;
/// Per-entry rows shown under Advanced.
const MAX_ADVANCED_ENTRIES: usize = 20;

/// Where a receipt came from. This, plus the recorded operation kinds, is the
/// only basis for grouping; nothing is classified from message text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum Source {
    PbpExport,
    DuplicateQuarantine,
    PlayingLibrary,
    CanonicalOrganisation,
    MameReconstruction,
    MameInternalRepair,
    /// A lossless recompression (ISO to RVZ): its output journal, or the
    /// paired journal that moved the original to the recoverable folder.
    Recompression,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum Family {
    VerificationRename,
    Repair,
    Organisation,
    Mame,
}

impl Family {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::VerificationRename => "Renamed and moved files",
            Self::Repair => "Repairs and conversions",
            Self::Organisation => "Links and copies",
            Self::Mame => "MAME",
        }
    }
}

/// How an operation ended, from the recorded transaction state only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Completed,
    /// The operation stopped and changed nothing.
    Failed,
    /// The operation stopped after changing some, but not all, items.
    StoppedPartway {
        applied: usize,
        total: usize,
    },
    /// Undone: the changes were reversed.
    Undone,
    /// Settled without a single file having been changed (refused, or
    /// stopped before the first one).
    NothingChanged,
    /// A link export undone in part: some links removed, the rest kept
    /// (still used by a game list, or not yet checkable). Undo again
    /// rechecks.
    PartlyUndone {
        removed: usize,
        kept: usize,
    },
    /// A bulk rename of which some files are back under their old names and
    /// some are still renamed.
    PartlyPutBack {
        back: usize,
        still: usize,
    },
    /// An Undo that did not finish and that games cannot describe (no game
    /// back yet, every game back but other files left, or links and copies):
    /// counted in files.
    UndoUnfinished {
        back: usize,
        still: usize,
    },
    /// A move to quarantine of which files were since put back or removed for
    /// good; counted in files.
    Quarantine {
        still: usize,
        back: usize,
        gone: usize,
    },
    /// Interrupted, or an undo that did not finish; recovery state is recorded.
    NeedsAttention,
}

impl Outcome {
    pub(super) fn label(self) -> String {
        match self {
            Self::Completed => "Completed".into(),
            Self::Failed => "Failed".into(),
            Self::StoppedPartway { applied, total } => {
                format!("Stopped partway ({applied} of {total} done)")
            }
            Self::Undone => "Undone".into(),
            Self::NothingChanged => "Nothing was changed".into(),
            Self::PartlyUndone { removed, kept } => {
                format!("Partly undone ({removed} removed, {kept} kept)")
            }
            Self::PartlyPutBack { back, still } => {
                format!("Partly undone ({back} of {} games back)", back + still)
            }
            Self::UndoUnfinished { back, still } => {
                format!(
                    "Undo did not finish ({still} of {} files still to put back)",
                    back + still
                )
            }
            Self::Quarantine { still, back, gone } => {
                let mut parts = Vec::new();
                for (files, what) in [
                    (still, "still in quarantine"),
                    (back, "put back"),
                    (gone, "removed for good"),
                ] {
                    if files > 0 {
                        parts.push(format!("{files} {what}"));
                    }
                }
                parts.join(", ")
            }
            Self::NeedsAttention => "Needs attention".into(),
        }
    }
}

/// Whether an entry can be undone, and why not. Derived from the receipt only;
/// whether it is still *safe now* is answered by the preview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum UndoStatus {
    Available,
    AlreadyUndone,
    Unavailable(String),
    NeedsReview(String),
}

impl UndoStatus {
    pub(super) fn label(&self) -> &'static str {
        match self {
            Self::Available => "Undo available",
            Self::AlreadyUndone => "Already undone",
            Self::Unavailable(_) => "Undo unavailable",
            Self::NeedsReview(_) => "Undo needs review",
        }
    }
}

/// A catalogue game that exactly equals a path recorded in the receipt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct GameRef {
    pub id: i64,
    pub title: String,
    pub platform: String,
}

/// Where a person should go to work with this operation now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Handoff {
    pub label: &'static str,
    pub route: Route,
    /// Opening the destination must first select exactly this receipt's
    /// transaction there (ROM Organisation Undo by id).
    pub selects_organisation: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FailureFacts {
    pub attempted: String,
    pub changed: String,
    pub cleanup: String,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct HistoryEntry {
    pub transaction_id: String,
    pub source: Source,
    pub family: Family,
    pub summary: String,
    pub outcome: Outcome,
    /// Unix seconds, only when the receipt records one.
    pub when: Option<u64>,
    /// When it was begun, and when its last file was changed: both only when
    /// the record says so.
    pub ran: Option<(u64, u64)>,
    pub undone_when: Option<u64>,
    /// The systems of its games, by the library's names for them.
    pub systems: Vec<String>,
    /// Each renamed or moved file by its old and new name.
    pub names: super::history_changes::Names,
    /// For a rename: how many games it was for, and how each ended.
    pub done: Option<archivefs_core::dat::rom_organisation::game_rename::GamesDone>,
    /// Neutral target context (file/set/folder), never a guessed game.
    pub target: Option<String>,
    /// Games whose catalogue path exactly equals a recorded receipt path.
    pub games: Vec<GameRef>,
    pub undo: UndoStatus,
    pub handoff: Handoff,
    pub failure: Option<FailureFacts>,
    pub advanced: Vec<(String, String)>,
    pub transaction: RenameTransaction,
    pub journal_dir: Option<PathBuf>,
    /// RetroArch playlist changes made for this entry (read-only), from the
    /// record kept beside the journals. `Err` when that record is unreadable.
    pub playlists: Option<std::sync::Arc<Result<PlaylistRecord, String>>>,
    /// What became of RetroArch's cheat files and play-time logs of these
    /// games, in words (`None`: there were none).
    pub by_name: Option<String>,
    /// For a RetroDECK export: its combined operation's phase, read from its
    /// own receipt (`None` when that receipt is missing or unreadable).
    pub retrodeck_phase: Option<archivefs_core::launch::es_de_publish::operation::Phase>,
}

fn plural(count: usize, one: &str, many: &str) -> String {
    if count == 1 {
        format!("1 {one}")
    } else {
        format!("{count} {many}")
    }
}

fn nonzero(unix: u64) -> Option<u64> {
    (unix > 0).then_some(unix)
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

fn applied_count(transaction: &RenameTransaction) -> usize {
    transaction
        .entries
        .iter()
        .filter(|entry| entry.state == EntryState::Applied)
        .count()
}

fn is_link_operation(operation: &TransactionOperation) -> bool {
    matches!(
        operation,
        TransactionOperation::CreateSymlink { .. }
            | TransactionOperation::CreateHardlink { .. }
            | TransactionOperation::CreateCopy { .. }
    )
}

/// A link export some of whose links an Undo already removed while the rest
/// were kept: read from the receipt, so it is the same after a restart.
fn partly_undone(transaction: &RenameTransaction) -> Option<Outcome> {
    if transaction.state != TransactionState::Applied
        || !transaction
            .entries
            .iter()
            .all(|entry| is_link_operation(&entry.operation))
    {
        return None;
    }
    let removed = transaction
        .entries
        .iter()
        .filter(|entry| entry.state == EntryState::RolledBack)
        .count();
    let kept = applied_count(transaction);
    (removed > 0 && kept > 0).then_some(Outcome::PartlyUndone { removed, kept })
}

/// Some games of a rename are back and some still renamed, from the journal.
fn partly_put_back(transaction: &RenameTransaction) -> Option<Outcome> {
    let (back, _) = games_back(transaction);
    // A game that was never renamed has nothing to put back.
    let total = games_moved(transaction);
    (back > 0 && back < total).then_some(Outcome::PartlyPutBack {
        back,
        still: total - back,
    })
}

use archivefs_core::dat::rom_organisation::game_rename::{
    games_back, games_moved, moved_counts, was_moved,
};

/// `None` while every file is where the move put it.
fn quarantine_outcome(transaction: &RenameTransaction) -> Option<Outcome> {
    use archivefs_core::repair::quarantine_removal::removed_for_good;
    let count = |test: &dyn Fn(&TransactionEntry) -> bool| {
        transaction.entries.iter().filter(|one| test(one)).count()
    };
    let (still, back, gone) = (
        count(&super::duplicate_undo::needs_restore),
        count(&|one| one.state == EntryState::RolledBack),
        count(&|one| removed_for_good(one).is_some()),
    );
    let settled = transaction.state == TransactionState::Applied;
    (gone > 0 || settled && back > 0).then_some(Outcome::Quarantine { still, back, gone })
}

fn outcome_of(transaction: &RenameTransaction, source: Source) -> Outcome {
    if source == Source::DuplicateQuarantine
        && matches!(
            transaction.state,
            TransactionState::Applied | TransactionState::RolledBack
        )
        && let Some(outcome) = quarantine_outcome(transaction)
    {
        return outcome;
    }
    match transaction.state {
        TransactionState::Applied | TransactionState::RolledBack
            if source == Source::CanonicalOrganisation
                && !transaction.entries.iter().any(was_moved) =>
        {
            Outcome::NothingChanged
        }
        // A rename an Undo put partly back (games held back) reads so from
        // its journal, after a restart too; counted in games.
        TransactionState::Applied if source == Source::CanonicalOrganisation => {
            partly_put_back(transaction)
                .or_else(|| partly_undone(transaction))
                .unwrap_or(Outcome::Completed)
        }
        TransactionState::Applied => partly_undone(transaction).unwrap_or(Outcome::Completed),
        // A rename whose Undo left games behind says how many, and is retried.
        TransactionState::RollbackFailed if source == Source::CanonicalOrganisation => {
            partly_put_back(transaction).unwrap_or_else(|| {
                let count = |wanted: &[EntryState]| {
                    transaction
                        .entries
                        .iter()
                        .filter(|entry| wanted.contains(&entry.state))
                        .count()
                };
                Outcome::UndoUnfinished {
                    back: count(&[EntryState::RolledBack]),
                    still: count(&[
                        EntryState::Applied,
                        EntryState::RollbackFailed,
                        EntryState::RollingBack,
                    ]),
                }
            })
        }
        TransactionState::Finalised => Outcome::Completed,
        TransactionState::RolledBack
            if source == Source::DuplicateQuarantine && !transaction.is_fully_rolled_back() =>
        {
            Outcome::NeedsAttention
        }
        TransactionState::RolledBack => Outcome::Undone,
        TransactionState::ApplyFailed => {
            let applied = applied_count(transaction);
            if applied == 0 {
                Outcome::Failed
            } else {
                Outcome::StoppedPartway {
                    applied,
                    total: transaction.entries.len(),
                }
            }
        }
        TransactionState::Planned
        | TransactionState::Applying
        | TransactionState::RollingBack
        | TransactionState::Finalising
        | TransactionState::RollbackFailed => Outcome::NeedsAttention,
    }
}

fn undo_status_of(transaction: &RenameTransaction, source: Source) -> UndoStatus {
    if source == Source::Recompression
        && archivefs_core::lossless_recompress::recompress_output_id_of(transaction).is_some()
    {
        // Never a second, separate Undo: the conversion's own Undo moves the
        // original back and proves it before the RVZ is removed.
        return UndoStatus::Unavailable(
            "This is part of an RVZ conversion. Undo the conversion itself: that moves the original back first.".into(),
        );
    }
    match transaction.state {
        TransactionState::Applied if source == Source::PbpExport => UndoStatus::Unavailable(
            PBP_NO_UNDO.into(),
        ),
        TransactionState::RolledBack
            if source == Source::DuplicateQuarantine && !transaction.is_fully_rolled_back() =>
        {
            UndoStatus::NeedsReview(
                "The Undo receipt contradicts its entry states; manual review is required.".into(),
            )
        }
        TransactionState::RolledBack => UndoStatus::AlreadyUndone,
        TransactionState::Finalised => UndoStatus::Unavailable(
            "This replacement was finalised: its original was deleted on your confirmation, so it can no longer be undone."
                .into(),
        ),
        TransactionState::Finalising => UndoStatus::NeedsReview(
            "Finalising this replacement was interrupted. Undo is unavailable; finish or cancel it from the MAME rebuild page."
                .into(),
        ),
        TransactionState::Applied
            if source == Source::DuplicateQuarantine
                && quarantine_outcome(transaction).is_some()
                && !transaction
                    .entries
                    .iter()
                    .any(super::duplicate_undo::needs_restore) =>
        {
            UndoStatus::Unavailable(
                "Nothing of this move is in quarantine any more. What you had removed for good cannot be put back."
                    .into(),
            )
        }
        TransactionState::Applied if applied_count(transaction) > 0 => {
            // Quarantine undo runs in this page; the others run in the
            // workflow that owns their rollback.
            let _ = source;
            UndoStatus::Available
        }
        TransactionState::Applied => UndoStatus::Unavailable(
            "The receipt records no applied changes, so there is nothing to undo.".into(),
        ),
        TransactionState::ApplyFailed
            if applied_count(transaction) > 0
                && source == Source::PlayingLibrary
                && transaction
                    .entries
                    .iter()
                    .filter(|entry| entry.state == EntryState::Applied)
                    .all(|entry| entry.created_link_identity().is_some()) =>
        {
            UndoStatus::Available
        }
        TransactionState::ApplyFailed if applied_count(transaction) == 0 => {
            UndoStatus::Unavailable("Nothing was changed, so there is nothing to undo.".into())
        }
        TransactionState::RollbackFailed | TransactionState::RollingBack
            if source == Source::DuplicateQuarantine
                && transaction
                    .entries
                    .iter()
                    .any(super::duplicate_undo::needs_restore) =>
        {
            UndoStatus::Available
        }
        // A rename whose Undo left files behind can be tried again: the Undo
        // checks each one afresh and never overwrites.
        TransactionState::RollbackFailed
            if source == Source::CanonicalOrganisation
                && archivefs_core::dat::rom_organisation::is_organisation_transaction(
                    transaction,
                )
                && transaction
                    .entries
                    .iter()
                    .all(|entry| entry.operation == TransactionOperation::RenameMove) =>
        {
            UndoStatus::Available
        }
        TransactionState::RollbackFailed => UndoStatus::NeedsReview(
            "An earlier undo attempt did not finish. Its recovery state is recorded.".into(),
        ),
        TransactionState::Planned
        | TransactionState::Applying
        | TransactionState::ApplyFailed
        | TransactionState::RollingBack => UndoStatus::NeedsReview(
            "This operation did not finish normally. Review its recovery state before undoing."
                .into(),
        ),
    }
}

fn summary_of(transaction: &RenameTransaction, source: Source) -> String {
    let netted =
        archivefs_core::dat::rom_organisation::swap_groups::netted_for_display(transaction);
    let transaction = &*netted;
    let count = transaction.entries.len();
    match source {
        Source::Recompression => {
            match archivefs_core::lossless_recompress::receipt_of(transaction) {
                Some(receipt) => format!("Converted {} to RVZ", file_name(&receipt.source)),
                None => "Moved an original aside (part of an RVZ conversion)".into(),
            }
        }
        Source::PbpExport => "PS1 PBP playing-copy export".into(),
        Source::DuplicateQuarantine => format!(
            "Moved {} to quarantine (no disk space freed yet)",
            plural(count, "redundant file", "redundant files")
        ),
        Source::PlayingLibrary => format!(
            "Built a Playing Library ({})",
            plural(count, "link", "links")
        ),
        Source::MameInternalRepair => {
            format!("MAME internal repair ({} member(s))", count)
        }
        Source::MameReconstruction => {
            match transaction
                .unknown
                .get("mame_parent")
                .and_then(serde_json::Value::as_str)
            {
                Some(parent) => format!("Rebuilt MAME set {parent}"),
                None => "Rebuilt a MAME set".into(),
            }
        }
        Source::CanonicalOrganisation => {
            let links = transaction
                .entries
                .iter()
                .any(|entry| is_link_operation(&entry.operation));
            if links {
                format!(
                    "Organised {} as links or copies",
                    plural(count, "file", "files")
                )
            } else if let Some(text) = renamed_games_text(transaction) {
                text
            } else {
                let moved = transaction.entries.iter().filter(|e| was_moved(e)).count();
                if moved == 0 && settled(transaction.state) {
                    format!(
                        "Nothing was moved of the planned {}",
                        plural(count, "file", "files")
                    )
                } else if moved < count && settled(transaction.state) {
                    format!("Moved {moved} of {}", plural(count, "file", "files"))
                } else {
                    format!("Moved {}", plural(count, "file", "files"))
                }
            }
        }
    }
}

/// Whether an operation has ended, so its journal says what it did.
fn settled(state: TransactionState) -> bool {
    !matches!(
        state,
        TransactionState::Planned | TransactionState::Applying | TransactionState::RollingBack
    )
}

/// Plain words for a rename (a game renamed in place, with its own folder
/// and its saves): "Renamed 3 games and 2 saves (approved on the Rename
/// page)", "Renamed 2 of 4 games" when it stopped part way, "Nothing was
/// renamed of the planned 4 games" when no file moved. `None` when the
/// transaction moved files between folders.
pub(super) fn renamed_games_text(transaction: &RenameTransaction) -> Option<String> {
    use archivefs_core::dat::rename_apply::model::RECREATE_SOURCE_DIR_KEY;
    use archivefs_core::dat::rom_organisation::game_rename::APPROVAL_SURFACE_KEY;
    use archivefs_core::dat::rom_organisation::game_rename::SAVE_ENTRY_KEY as SAVE_KEY;
    let is_save = |entry: &TransactionEntry| entry.unknown.contains_key(SAVE_KEY);
    let games: Vec<_> = transaction.entries.iter().filter(|e| !is_save(e)).collect();
    // A move into another folder is only a rename when it is the game's own
    // folder being renamed with it.
    if !games.iter().all(|entry| {
        entry.source_path.parent() == entry.destination_path.parent()
            || entry.unknown.contains_key(RECREATE_SOURCE_DIR_KEY)
    }) {
        return None;
    }
    let counts = archivefs_core::dat::rom_organisation::game_rename::rename_counts(transaction);
    let approver = games
        .iter()
        .find_map(|entry| entry.unknown.get(APPROVAL_SURFACE_KEY))
        .and_then(|value| value.as_str());
    // A rename that never finished never claims to have renamed: "Rename of
    // 4 games" (CHRONOS J2 2026-12-25: "Renamed 4 games" for one that had
    // changed nothing). Its outcome line says how it ended.
    let moved = moved_counts(transaction);
    let ended = settled(transaction.state);
    let nothing = ended && moved.files() == 0;
    // Each number is what the journal says was renamed, of what was planned.
    let part = ended && !nothing && moved.files() < counts.files();
    let number = |done: usize, planned: usize, one: &str, many: &str| {
        let planned = plural(planned, one, many);
        if part {
            format!("{done} of {planned}")
        } else {
            planned
        }
    };
    let mut text =
        if counts.folders == 0 && counts.saves == 0 && counts.disc_files == 0 && approver.is_none()
        {
            number(moved.games, counts.games, "file", "files")
        } else {
            number(moved.games, counts.games, "game", "games")
        };
    if counts.folders > 0 {
        let folders = number(moved.folders, counts.folders, "folder", "folders");
        text.push_str(&format!(" with {folders}"));
    }
    if counts.disc_files > 0 {
        let others = number(
            moved.disc_files,
            counts.disc_files,
            "other file",
            "other files",
        );
        text.push_str(&format!(" with {others} of its disc set"));
    }
    if counts.saves > 0 {
        let saves = number(moved.saves, counts.saves, "save", "saves");
        text.push_str(&format!(" and {saves}"));
    }
    text = if nothing {
        format!("Nothing was renamed of the planned {text}")
    } else if ended {
        format!("Renamed {text}")
    } else {
        format!("Rename of {text}")
    };
    match approver {
        Some("assistant_chat") => text.push_str(" (approved in Mr Wizzy's chat)"),
        Some("rename_page") => text.push_str(" (approved on the Rename page)"),
        _ => {}
    }
    Some(text)
}

fn family_of(transaction: &RenameTransaction, source: Source) -> Family {
    match source {
        Source::Recompression => Family::Repair,
        Source::PbpExport => Family::Repair,
        Source::DuplicateQuarantine => Family::Repair,
        Source::PlayingLibrary => Family::Organisation,
        Source::MameReconstruction | Source::MameInternalRepair => Family::Mame,
        Source::CanonicalOrganisation => {
            if transaction
                .entries
                .iter()
                .any(|entry| is_link_operation(&entry.operation))
            {
                Family::Organisation
            } else {
                Family::VerificationRename
            }
        }
    }
}

fn target_of(transaction: &RenameTransaction, source: Source) -> Option<String> {
    let netted =
        archivefs_core::dat::rom_organisation::swap_groups::netted_for_display(transaction);
    let transaction = &*netted;
    let first = transaction.entries.first()?;
    Some(match source {
        Source::PlayingLibrary => transaction.source_scan_root.clone(),
        Source::DuplicateQuarantine => transaction.source_scan_root.clone(),
        _ => {
            let name = file_name(&first.destination_path);
            match transaction.entries.len() {
                1 => name,
                more => format!("{name} and {} more", more - 1),
            }
        }
    })
}

/// The route that owns this family's current workflow.
fn handoff_for(source: Source, family: Family) -> Handoff {
    match (source, family) {
        (Source::Recompression, _) => Handoff {
            label: "Open Storage",
            route: Route::Section(Section::Storage),
            selects_organisation: false,
        },
        (Source::DuplicateQuarantine, _) => Handoff {
            label: "Open Duplicates",
            route: Route::Section(Section::Duplicates),
            selects_organisation: false,
        },
        (Source::MameReconstruction | Source::MameInternalRepair, _) => Handoff {
            label: "Open MAME workflow",
            route: Route::MameWorkflow,
            selects_organisation: false,
        },
        (_, Family::VerificationRename) => Handoff {
            label: "Open DATs & Verification",
            route: Route::Section(Section::DatVerification),
            selects_organisation: false,
        },
        _ => Handoff {
            label: "Open Organisation",
            route: Route::Section(Section::Build),
            selects_organisation: false,
        },
    }
}

/// A ROM Organisation rename or move opens its own page with exactly this
/// transaction selected; every other canonical receipt keeps its handoff.
fn handoff_of(transaction: &RenameTransaction, source: Source, family: Family) -> Handoff {
    if source == Source::CanonicalOrganisation
        && archivefs_core::dat::rom_organisation::is_organisation_transaction(transaction)
    {
        // Quick Rename draws the selected transaction with its Undo button;
        // the Organisation landing page does not.
        return Handoff {
            label: "Open Undo in Rename Games",
            route: Route::RenameGames,
            selects_organisation: true,
        };
    }
    handoff_for(source, family)
}

fn failure_facts(transaction: &RenameTransaction, source: Source) -> Option<FailureFacts> {
    let outcome = outcome_of(transaction, source);
    if !matches!(
        outcome,
        Outcome::Failed | Outcome::StoppedPartway { .. } | Outcome::NeedsAttention
    ) {
        return None;
    }
    let total = transaction.entries.len();
    let applied = applied_count(transaction);
    let rolled_back = transaction
        .entries
        .iter()
        .filter(|entry| entry.state == EntryState::RolledBack)
        .count();
    let attempted = format!("It tried to change {}.", plural(total, "item", "items"));
    let changed = match outcome {
        Outcome::Failed if rolled_back > 0 => {
            format!("{rolled_back} of {total} were changed and then reversed; no change remains.")
        }
        Outcome::Failed => "No file was changed; your originals are as they were.".to_string(),
        _ if applied == 0 && rolled_back == 0 => {
            "The receipt records no completed change.".to_string()
        }
        _ => format!(
            "{} of {} changed before it stopped.",
            applied + rolled_back,
            total
        ),
    };
    let cleanup = if rolled_back > 0 {
        format!(
            "{} reversed. Whether anything else was cleaned up is not recorded.",
            plural(rolled_back, "change", "changes")
        )
    } else {
        "Cleanup is not recorded for this operation.".into()
    };
    let reason = transaction
        .entries
        .iter()
        .find_map(|entry| entry.failure_reason.clone())
        .or_else(|| {
            transaction
                .entries
                .iter()
                .flat_map(|entry| entry.preflight_failures.iter().cloned())
                .next()
        });
    Some(FailureFacts {
        attempted,
        changed,
        cleanup,
        reason,
    })
}

fn advanced_of(
    transaction: &RenameTransaction,
    journal_dir: Option<&Path>,
) -> Vec<(String, String)> {
    let netted =
        archivefs_core::dat::rom_organisation::swap_groups::netted_for_display(transaction);
    let transaction = &*netted;
    let mut rows = vec![
        ("Transaction ID".into(), transaction.transaction_id.clone()),
        (
            "Recorded state".into(),
            match transaction.state {
                TransactionState::RollingBack => {
                    "Undo was started and has not finished. Undo again completes it"
                }
                state => state.label(),
            }
            .into(),
        ),
        (
            "Created (unix)".into(),
            transaction.created_at_unix.to_string(),
        ),
        (
            "Plan generation".into(),
            transaction.plan_generation.to_string(),
        ),
        (
            "Working folder".into(),
            transaction.source_scan_root.clone(),
        ),
    ];
    if let Some(dir) = journal_dir {
        rows.push(("Journal folder".into(), dir.display().to_string()));
    }
    if let Some(version) = &transaction.classifier_version {
        rows.push(("Classifier version".into(), version.clone()));
    }
    for (key, value) in &transaction.unknown {
        rows.push((format!("Provenance: {key}"), value.to_string()));
    }
    if let Some(resolution) = &transaction.recovery_resolution {
        rows.push(("Recovery resolution".into(), format!("{resolution:?}")));
    }
    for (index, entry) in transaction
        .entries
        .iter()
        .take(MAX_ADVANCED_ENTRIES)
        .enumerate()
    {
        rows.push((
            format!("Item {} from", index + 1),
            entry.source_path.display().to_string(),
        ));
        rows.push((
            format!("Item {} to", index + 1),
            entry.destination_path.display().to_string(),
        ));
        rows.push((
            format!("Item {} state", index + 1),
            match entry.state {
                EntryState::RollingBack => {
                    "Undo was moving this file; it may be back already. EmuWiz checks the disk at the next Undo"
                }
                state => state.label(),
            }
            .into(),
        ));
        if let Some(freshness) = &entry.identity.freshness {
            let hash: String = freshness
                .sha256
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            rows.push((format!("Item {} SHA-256", index + 1), hash));
        }
        if let Some(reason) = &entry.failure_reason {
            rows.push((format!("Item {} error", index + 1), reason.clone()));
        }
        for failure in &entry.preflight_failures {
            rows.push((format!("Item {} preflight", index + 1), failure.clone()));
        }
        if let Some(at) = entry.applied_at_unix {
            rows.push((format!("Item {} applied (unix)", index + 1), at.to_string()));
        }
        if let Some(at) = entry.rolled_back_at_unix {
            rows.push((format!("Item {} undone (unix)", index + 1), at.to_string()));
        }
    }
    if transaction.entries.len() > MAX_ADVANCED_ENTRIES {
        rows.push((
            "More items".into(),
            format!(
                "{} further item(s) are in the journal",
                transaction.entries.len() - MAX_ADVANCED_ENTRIES
            ),
        ));
    }
    rows
}

impl HistoryEntry {
    /// A record shown read-only: its original time, workflow, outcome and
    /// summary under an unmistakable status, with ordinary Undo disabled.
    /// Built from what was read; nothing is read or written here.
    pub(super) fn from_evidence(
        item: &archivefs_core::dat::rename_apply::seal::JournalEvidence,
    ) -> Self {
        let placeholder;
        let (transaction, source) = match &item.transaction {
            Some(transaction) => (transaction, source_of(transaction)),
            None => {
                placeholder = RenameTransaction {
                    transaction_id: item.file_id.clone(),
                    plan_generation: 0,
                    classifier_version: None,
                    created_at_unix: 0,
                    source_scan_root: String::new(),
                    state: TransactionState::Planned,
                    entries: Vec::new(),
                    created_directories: Vec::new(),
                    recovery_resolution: None,
                    recovery_resolved_at_unix: None,
                    unknown: Default::default(),
                };
                (&placeholder, Source::CanonicalOrganisation)
            }
        };
        let mut entry = Self::from_transaction(transaction, source, None);
        let recorded = if item.transaction.is_some() {
            entry.summary.clone()
        } else {
            format!("File {}", file_name(&item.file))
        };
        entry.summary = format!("{} · {recorded}", item.status.title());
        // A key of its own: never merged with, or selected as, another record
        // that shares its transaction id.
        entry.transaction_id = format!("evidence:{}", item.file.display());
        entry.undo = UndoStatus::Unavailable(item.status.explanation());
        if item.transaction.is_none() {
            entry.outcome = Outcome::NeedsAttention;
            entry.target = Some(item.file.display().to_string());
        }
        entry.journal_dir = None;
        entry
            .advanced
            .insert(0, ("Record status".into(), item.status.title().into()));
        entry
            .advanced
            .insert(1, ("Record file".into(), item.file.display().to_string()));
        entry.advanced.insert(
            2,
            (
                "Record folder".into(),
                if item.legacy_namespace {
                    "Legacy (written before sealed Undo records)".into()
                } else {
                    "Sealed records folder".into()
                },
            ),
        );
        entry
    }

    pub(super) fn from_transaction(
        transaction: &RenameTransaction,
        source: Source,
        journal_dir: Option<&Path>,
    ) -> Self {
        let family = family_of(transaction, source);
        let when = transaction
            .entries
            .iter()
            .filter_map(|entry| entry.applied_at_unix)
            .max()
            .and_then(nonzero)
            .or_else(|| nonzero(transaction.created_at_unix));
        let last = transaction
            .entries
            .iter()
            .filter_map(|entry| entry.applied_at_unix)
            .max();
        let ran = nonzero(transaction.created_at_unix)
            .zip(last)
            .filter(|(begun, last)| begun <= last && settled(transaction.state));
        let undone_when =
            if source == Source::DuplicateQuarantine && !transaction.is_fully_rolled_back() {
                None
            } else {
                transaction
                    .entries
                    .iter()
                    .filter_map(|entry| entry.rolled_back_at_unix)
                    .max()
                    .and_then(nonzero)
            };
        let coordinated = journal_dir
            .map(|dir| {
                archivefs_core::launch::es_de_publish::operation::is_coordinated(dir, transaction)
            })
            .unwrap_or_else(|| {
                Ok(transaction
                    .unknown
                    .keys()
                    .any(|k| k.starts_with("retrodeck_")))
            });
        let owned = matches!(coordinated, Ok(true))
            || transaction
                .unknown
                .keys()
                .any(|key| key.starts_with("retrodeck_"));
        let ownership_unavailable = coordinated.is_err();
        let combined_phase = if owned {
            journal_dir.and_then(|dir| {
                archivefs_core::launch::es_de_publish::operation::inspect(
                    dir,
                    &transaction.transaction_id,
                )
                .ok()
                .filter(|outcome| outcome.transaction == *transaction)
                .map(|outcome| outcome.phase)
            })
        } else {
            None
        };
        // A bulk rename is netted once for the three texts that name files.
        let netted =
            archivefs_core::dat::rom_organisation::swap_groups::netted_for_display(transaction);
        let undo = match coordinated {
            Ok(false) => undo_status_of(transaction, source),
            // A completed combined operation is undone here, as one.
            Ok(true)
                if combined_phase
                    == Some(archivefs_core::launch::es_de_publish::operation::Phase::Completed) =>
            {
                UndoStatus::Available
            }
            Ok(true) => UndoStatus::NeedsReview(RETRODECK_NEEDS_RECOVERY.into()),
            Err(error) => UndoStatus::NeedsReview(format!(
                "Receipt ownership cannot be checked: {error}. Preserve evidence; independent Undo is blocked."
            )),
        };
        Self {
            transaction_id: transaction.transaction_id.clone(),
            source,
            family,
            summary: if owned {
                "RetroDECK projection: links and game list".into()
            } else {
                summary_of(&netted, source)
            },
            outcome: if owned {
                match combined_phase {
                    Some(archivefs_core::launch::es_de_publish::operation::Phase::Completed) => {
                        partly_undone(transaction).unwrap_or(Outcome::Completed)
                    }
                    Some(archivefs_core::launch::es_de_publish::operation::Phase::Restored) => {
                        Outcome::Undone
                    }
                    _ => Outcome::NeedsAttention,
                }
            } else if ownership_unavailable {
                Outcome::NeedsAttention
            } else {
                outcome_of(transaction, source)
            },
            when,
            ran,
            undone_when,
            systems: Vec::new(),
            done: (family == Family::VerificationRename)
                .then(|| archivefs_core::dat::rom_organisation::game_rename::games_done(&netted)),
            names: Default::default(),
            target: target_of(&netted, source),
            games: Vec::new(),
            undo,
            handoff: handoff_of(transaction, source, family),
            failure: failure_facts(transaction, source),
            advanced: advanced_of(&netted, journal_dir),
            transaction: transaction.clone(),
            journal_dir: journal_dir.map(Path::to_path_buf),
            playlists: journal_dir.and_then(|dir| {
                playlist_follow::load_record(
                    &playlist_follow::record_folder(dir),
                    &transaction.transaction_id,
                )
                .transpose()
                .map(std::sync::Arc::new)
            }),
            by_name: journal_dir.and_then(|dir| {
                archivefs_core::dat::rom_organisation::by_name_follow::account(
                    dir,
                    &[transaction.transaction_id.as_str()],
                )
            }),
            retrodeck_phase: combined_phase,
        }
    }

    /// Paths this receipt records. Used only for exact catalogue matching.
    fn recorded_paths(&self) -> impl Iterator<Item = &Path> {
        self.transaction.entries.iter().flat_map(|entry| {
            [
                entry.source_path.as_path(),
                entry.destination_path.as_path(),
            ]
        })
    }
}

/// Every receipt the page knows, as borrowed from the existing stores.
pub(super) struct HistorySources<'a> {
    pub quarantine: &'a [DuplicateRepairRecord],
    pub playing_library: &'a [RenameTransaction],
    pub organisation: &'a [RenameTransaction],
    pub mame: &'a [RenameTransaction],
    /// Legacy, unsealed, changed or unreadable records: shown, never undone.
    pub evidence: &'a [archivefs_core::dat::rename_apply::seal::JournalEvidence],
}

/// Either journal of a lossless recompression, from its recorded keys.
fn is_recompression_half(transaction: &RenameTransaction) -> bool {
    use archivefs_core::lossless_recompress as rvz;
    rvz::is_lossless_recompress_output(transaction)
        || rvz::recompress_output_id_of(transaction).is_some()
}

/// Which workflow a sealed receipt belongs to, from what it recorded.
pub(super) fn source_of(transaction: &RenameTransaction) -> Source {
    use archivefs_core::dat::rename_apply::model::TransactionOperation;
    if transaction.source_scan_root == "verified-ps1-pbp-export-v1" {
        Source::PbpExport
    } else if is_recompression_half(transaction) {
        Source::Recompression
    } else if transaction.entries.iter().any(|entry| {
        entry.destination_path.components().any(|component| {
            component.as_os_str() == archivefs_core::repair::QUARANTINE_DIRECTORY_NAME
        })
    }) {
        Source::DuplicateQuarantine
    } else if transaction
        .unknown
        .contains_key("mame_internal_repair_plan_digest")
    {
        Source::MameInternalRepair
    } else if transaction
        .unknown
        .get("workflow")
        .and_then(serde_json::Value::as_str)
        == Some(archivefs_core::dat::mame_merged_reconstruction::MAME_RECONSTRUCTION_WORKFLOW)
    {
        Source::MameReconstruction
    } else if transaction
        .entries
        .iter()
        .any(|entry| matches!(entry.operation, TransactionOperation::CreateSymlink { .. }))
    {
        Source::PlayingLibrary
    } else {
        Source::CanonicalOrganisation
    }
}

/// Builds the entries newest first, then attaches exact game associations.
/// Reads no filesystem. A game is associated only when its catalogue path is
/// byte-for-byte equal to a path in the receipt; resemblance is never used.
pub(super) fn build_entries(
    sources: &HistorySources<'_>,
    library: Option<&Library>,
) -> Vec<HistoryEntry> {
    let mut entries: Vec<HistoryEntry> = Vec::new();
    let (selections, single) = quarantine_selections(sources.quarantine);
    for record in single {
        entries.push(HistoryEntry::from_transaction(
            &record.transaction,
            Source::DuplicateQuarantine,
            Some(&record.journal_dir),
        ));
    }
    entries.extend(selections.values().filter_map(|all| one_selection(all)));
    for transaction in sources.playing_library {
        entries.push(HistoryEntry::from_transaction(
            transaction,
            Source::PlayingLibrary,
            None,
        ));
    }
    let bulk = BulkRenames::of(sources.organisation);
    for transaction in sources.organisation {
        use archivefs_core::lossless_recompress as rvz;
        if bulk.holds(transaction) {
            continue;
        }
        // The journal that moved an original aside is part of its conversion,
        // not a second entry: it is folded into the conversion when that is
        // loaded too (and shown, never separately undoable, when it is not).
        if let Some(output_id) = rvz::recompress_output_id_of(transaction)
            && sources
                .organisation
                .iter()
                .any(|other| other.transaction_id == output_id)
        {
            continue;
        }
        let mut entry = HistoryEntry::from_transaction(transaction, source_of(transaction), None);
        if rvz::is_lossless_recompress_output(transaction)
            && sources.organisation.iter().any(|other| {
                rvz::recompress_output_id_of(other) == Some(transaction.transaction_id.as_str())
                    && other.state == TransactionState::Applied
            })
        {
            entry
                .summary
                .push_str("; the original is in the recoverable folder");
        }
        entries.push(entry);
    }
    entries.extend(bulk.entries(sources.organisation));
    for transaction in sources.mame {
        entries.push(HistoryEntry::from_transaction(
            transaction,
            Source::MameReconstruction,
            None,
        ));
    }
    for item in sources.evidence {
        entries.push(HistoryEntry::from_evidence(item));
    }
    // Newest first; an entry with no recorded time sorts last, never first.
    entries.sort_by(|a, b| b.when.cmp(&a.when));
    if let Some(library) = library
        && !entries.is_empty()
    {
        attach_games(&mut entries, library);
    }
    entries
}

type Selections<'a> = BTreeMap<&'a str, Vec<&'a DuplicateRepairRecord>>;

/// The receipts of one approved selection of duplicates together, oldest
/// first, and every other one by itself. One that did not finish normally
/// keeps its own row, so its recovery is not hidden.
fn quarantine_selections(
    records: &[DuplicateRepairRecord],
) -> (Selections<'_>, Vec<&DuplicateRepairRecord>) {
    let mut selections = Selections::new();
    let mut single = Vec::new();
    for record in records {
        let one = &record.transaction;
        let finished = match one.state {
            TransactionState::Applied | TransactionState::RollbackFailed => true,
            TransactionState::RolledBack => one.is_fully_rolled_back(),
            _ => false,
        };
        match archivefs_core::repair::quarantine_run_of(one).filter(|_| finished) {
            Some(run) => selections.entry(run).or_default().push(record),
            None => single.push(record),
        }
    }
    for all in selections.values_mut() {
        all.sort_by_key(|record| {
            (
                record.transaction.created_at_unix,
                &record.transaction.transaction_id,
            )
        });
    }
    (selections, single)
}

/// One row with one Undo for a whole selection, under the id of the receipt
/// that is put back last.
fn one_selection(all: &[&DuplicateRepairRecord]) -> Option<HistoryEntry> {
    let aside = |record: &&&DuplicateRepairRecord| {
        record
            .transaction
            .entries
            .iter()
            .any(super::duplicate_undo::needs_restore)
    };
    let shown = all.iter().rev().find(aside).or(all.last())?;
    let mut whole = shown.transaction.clone();
    whole.entries = all
        .iter()
        .flat_map(|record| record.transaction.entries.iter().cloned())
        .collect();
    let any = |state| all.iter().any(|record| record.transaction.state == state);
    whole.state = if any(TransactionState::RollbackFailed) {
        TransactionState::RollbackFailed
    } else if any(TransactionState::Applied) {
        TransactionState::Applied
    } else {
        TransactionState::RolledBack
    };
    Some(HistoryEntry::from_transaction(
        &whole,
        Source::DuplicateQuarantine,
        Some(&shown.journal_dir),
    ))
}

/// What Undo also puts back, said before it is confirmed.
fn undo_followers(record: Option<&Result<PlaylistRecord, String>>) -> Option<&'static str> {
    let record = record?.as_ref().ok()?;
    record
        .events
        .iter()
        .any(|event| event.target != Target::Romm)
        .then_some(
            "The saves, artwork, manuals, game lists (gamelist.xml and metadata.pegasus.txt) and playlist entries that followed the new names are put back too.",
        )
}

/// The journals of bulk renames that were applied in several steps: what one
/// press of Rename did is ONE History row with one Undo, after a restart too,
/// also when the games that trade names were renamed as a group of their own
/// (owner 2027-01-02: one rename of 147 games stood here as 145 and 2). Every
/// step records the Apply it is from, and nothing else joins two of them. A
/// step that did not finish normally keeps its own row, so its recovery is not
/// hidden. Journals that record no group are never grouped by guesswork.
struct BulkRenames<'a> {
    /// By Apply, its steps in the order they were renamed.
    groups: BTreeMap<String, Vec<&'a RenameTransaction>>,
}

impl<'a> BulkRenames<'a> {
    fn of(transactions: &'a [RenameTransaction]) -> Self {
        use archivefs_core::dat::rom_organisation::game_rename::{
            in_order_of_rename, rename_operation_of,
        };
        let mut groups: BTreeMap<String, Vec<&RenameTransaction>> = BTreeMap::new();
        for transaction in transactions {
            let grouped = match transaction.state {
                TransactionState::Applied | TransactionState::RollbackFailed => true,
                TransactionState::RolledBack => transaction.is_fully_rolled_back(),
                _ => false,
            };
            if grouped
                && source_of(transaction) == Source::CanonicalOrganisation
                && let Some(operation) = rename_operation_of(transaction)
            {
                groups.entry(operation).or_default().push(transaction);
            }
        }
        for steps in groups.values_mut() {
            in_order_of_rename(steps);
        }
        Self { groups }
    }

    fn holds(&self, transaction: &RenameTransaction) -> bool {
        self.groups
            .values()
            .flatten()
            .any(|step| step.transaction_id == transaction.transaction_id)
    }

    fn entries(&self, all: &[RenameTransaction]) -> Vec<HistoryEntry> {
        use archivefs_core::dat::rom_organisation::game_rename::rename_operation_of;
        use archivefs_core::dat::rom_organisation::swap_groups::netted_for_display;
        let mut entries = Vec::new();
        for (id, steps) in &self.groups {
            // The step Undo is opened on: the newest one still renamed, else
            // the newest whose Undo did not finish, else the newest.
            let newest =
                |wanted: TransactionState| steps.iter().rev().find(|step| step.state == wanted);
            let representative = newest(TransactionState::Applied)
                .or_else(|| newest(TransactionState::RollbackFailed))
                .or_else(|| steps.last());
            let Some(representative) = representative else {
                continue;
            };
            // Every step's files, so counts, games, the Undo preview and its
            // confirmation are those of the whole bulk rename.
            let mut whole = (*representative).clone();
            whole.entries = each_file_once(steps);
            // It began with its first step.
            whole.created_at_unix = steps
                .iter()
                .map(|step| step.created_at_unix)
                .filter(|at| *at > 0)
                .min()
                .unwrap_or(0);
            let states = |wanted| steps.iter().any(|step| step.state == wanted);
            whole.state = if states(TransactionState::RollbackFailed) {
                TransactionState::RollbackFailed
            } else if states(TransactionState::Applied) {
                TransactionState::Applied
            } else {
                TransactionState::RolledBack
            };
            let mut entry =
                HistoryEntry::from_transaction(&whole, Source::CanonicalOrganisation, None);
            // Games (a disc set once, saves not at all); a game whose Undo
            // failed or was held is still under its new name.
            // A game that went by a temporary name is one game.
            let (back, total) = {
                let games = netted_for_display(&whole);
                (games_back(&games).0, games_moved(&games))
            };
            if back > 0 && back < total {
                entry.outcome = Outcome::PartlyPutBack {
                    back,
                    still: total - back,
                };
            }
            entry.summary.push_str(" in one bulk rename");
            let journals = all
                .iter()
                .filter(|other| rename_operation_of(other).as_ref() == Some(id))
                .count();
            // The run's own totals: the same numbers as the recovery card.
            let counts =
                archivefs_core::dat::rom_organisation::game_rename::run_counts(all, id, None);
            if counts.parts_done < counts.parts_total || counts.not_started > 0 {
                entry
                    .summary
                    .push_str(&format!("; {}", super::organise::run_words(&counts)));
            }
            if journals > steps.len() {
                entry.summary.push_str(&format!(
                    "; {} listed separately because {} not finish normally (Undo here includes {})",
                    plural(journals - steps.len(), "step is", "steps are"),
                    if journals - steps.len() == 1 {
                        "it did"
                    } else {
                        "they did"
                    },
                    if journals - steps.len() == 1 {
                        "it"
                    } else {
                        "them"
                    },
                ));
            }
            entry.advanced.push((
                "Bulk rename journals".into(),
                steps
                    .iter()
                    .map(|step| step.transaction_id.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
            ));
            entries.push(entry);
        }
        entries
    }
}

/// The files of a bulk rename as the last part that renamed each left it. A
/// part that stopped also records the games it never reached, and Resume
/// renames those (and one it had to put back first) in a later part: counted
/// again they made 500 games "521", and a whole Undo "500 of 521 games back"
/// (window demonstration 2026-12-27).
fn each_file_once(
    steps: &[&RenameTransaction],
) -> Vec<archivefs_core::dat::rename_apply::TransactionEntry> {
    let every = || steps.iter().flat_map(|step| step.entries.iter());
    let mut last: HashMap<&Path, usize> = HashMap::new();
    for (at, entry) in every().enumerate() {
        if entry.state != EntryState::Skipped {
            last.insert(&entry.source_path, at);
        }
    }
    if last.is_empty() {
        return every().cloned().collect();
    }
    every()
        .enumerate()
        .filter(|(at, entry)| last.get(entry.source_path.as_path()) == Some(at))
        .map(|(_, entry)| entry.clone())
        .collect()
}

fn attach_games(entries: &mut [HistoryEntry], library: &Library) {
    let wanted: HashSet<&Path> = entries
        .iter()
        .flat_map(HistoryEntry::recorded_paths)
        .collect();
    if wanted.is_empty() {
        return;
    }
    let mut by_path: HashMap<&Path, GameRef> = HashMap::new();
    for game in &library.games {
        if wanted.contains(game.archive.absolute_path.as_path()) {
            by_path.insert(
                game.archive.absolute_path.as_path(),
                GameRef {
                    id: game.archive.id,
                    title: game.title.clone(),
                    platform: game.platform.clone(),
                },
            );
        }
    }
    for entry in entries {
        let mut seen = BTreeMap::new();
        for path in entry.recorded_paths() {
            if let Some(game) = by_path.get(path) {
                seen.entry(game.id).or_insert_with(|| game.clone());
            }
        }
        entry.games = seen.into_values().collect();
        let systems: std::collections::BTreeSet<_> = entry
            .games
            .iter()
            .map(|game| archivefs_core::platform::display_name_for(&game.platform).to_string())
            .collect();
        entry.systems = systems.into_iter().collect();
    }
}

// ----------------------------------------------------------------- filters

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum StatusFilter {
    #[default]
    All,
    UndoAvailable,
    Completed,
    Failed,
}

impl StatusFilter {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::UndoAvailable => "Undo available",
            Self::Completed => "Completed",
            Self::Failed => "Failed or needs attention",
        }
    }
}

/// Keeps the immutable catalogue snapshot alive without dumping the library.
#[derive(Clone)]
struct LibrarySnapshot(std::sync::Arc<Library>);

impl std::fmt::Debug for LibrarySnapshot {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_tuple("LibrarySnapshot")
            .field(&std::sync::Arc::as_ptr(&self.0))
            .finish()
    }
}

/// Presentation state only. Nothing here is written to any journal.
#[derive(Clone, Debug, Default)]
pub(super) struct HistoryViewState {
    pub status: StatusFilter,
    pub family: Option<Family>,
    /// The kind of change the whole page shows.
    pub kind: super::history_kinds::Kind,
    /// Only what was done to games of this system.
    pub system: Option<String>,
    /// Only what was done in the last so many days.
    pub days: Option<u64>,
    pub search: String,
    pub shown: usize,
    /// The entry asked for among the newest changes: brought into view once.
    pub find: Option<String>,
    /// Cached model and the cheap fingerprint it was built from.
    pub entries: Vec<HistoryEntry>,
    pub built_for: Option<u64>,
    /// Retain the snapshot so allocation reuse cannot disguise a library reload.
    built_library: Option<LibrarySnapshot>,
    /// Safety previews the person asked for, by transaction id.
    pub previews: BTreeMap<String, UndoPreview>,
    /// What an Undo of a rename or move would do with each game and its
    /// saves made since, by transaction id (owner 2026-12-22): read off the
    /// window thread with the safety check.
    pub save_outlooks: BTreeMap<String, Result<UndoSaveOutlook, String>>,
    /// Checks to start off the window thread (sent by the app), numbered so
    /// an older answer never replaces a newer one.
    pub check_requests: Vec<(String, u64)>,
    /// The check each transaction is waiting for ("Checking…" meanwhile).
    pub pending_checks: BTreeMap<String, u64>,
    pub next_check: u64,
    /// Games the last Undo of a transaction left as they are, with why.
    pub held: BTreeMap<String, HeldAfterUndo>,
    pub confirm_undo: Option<String>,
    /// For the export being confirmed: what Undo would do with ES-DE's game
    /// list, read once when the confirmation opens.
    /// Library Undo previews already asked for while the confirm window is
    /// open, so a refused or cancelled one is not asked for again each frame.
    pub game_list_requested: std::collections::BTreeSet<String>,
    /// Session-only links to the existing Activity results, by receipt id.
    pub undo_attempts: BTreeMap<String, u64>,
    /// Why the last confirmed Undo did not start, until the next attempt.
    pub notice: Option<String>,
}

pub(super) const ORGANISATION_UNDO_CONFIRM: &str = "Undo now";

/// What an Undo that held games back left: how many games are back, of how
/// many, and each held game with why.
#[derive(Clone, Debug, Default)]
pub(super) struct HeldAfterUndo {
    pub back: usize,
    pub total: usize,
    pub games: Vec<HeldGame>,
}

impl HistoryViewState {
    fn clear_filters(&mut self) {
        self.status = StatusFilter::All;
        self.family = self.kind.family();
        self.system = None;
        self.days = None;
        self.search.clear();
    }

    /// Makes sure the list shows this entry: no filter hides it and enough
    /// rows are drawn.
    fn bring_in(&mut self, id: &str) {
        self.clear_filters();
        if let Some(at) = self.entries.iter().position(|e| e.transaction_id == id) {
            self.shown = self.shown.max(at + 1);
        }
    }

    /// Starts the safety check (and, for a rename or move, what happens to
    /// saves made since) for `id` off the window thread.
    pub(super) fn request_check(&mut self, id: &str) {
        self.next_check += 1;
        self.pending_checks.insert(id.to_string(), self.next_check);
        self.check_requests.push((id.to_string(), self.next_check));
    }

    /// Takes a finished check; an older one than the latest asked for is
    /// dropped.
    pub(super) fn check_received(
        &mut self,
        id: String,
        number: u64,
        preview: UndoPreview,
        outlook: Option<Result<UndoSaveOutlook, String>>,
    ) {
        if self.pending_checks.get(&id) != Some(&number) {
            return;
        }
        self.pending_checks.remove(&id);
        self.previews.insert(id.clone(), preview);
        match outlook {
            Some(outlook) => {
                self.save_outlooks.insert(id, outlook);
            }
            None => {
                self.save_outlooks.remove(&id);
            }
        }
    }

    /// The check could not be started or did not answer: stop "Checking…".
    pub(super) fn check_failed(&mut self, id: &str) {
        self.pending_checks.remove(id);
    }
}
/// A linked-library export History may undo itself: one its own record
/// marks with the front end it was for. "generic" and "romm" are links only.
/// "es_de" may also have published game-list entries; those are recorded
/// beside its journal and undone with the links (changed entries are kept
/// together with their links). Exports made before the mark existed could
/// have published without a record, so they keep their hand-off.
fn undoes_here_as_plain_links(transaction: &RenameTransaction) -> bool {
    matches!(
        transaction
            .unknown
            .get("playing_library_profile")
            .and_then(serde_json::Value::as_str),
        Some("generic" | "romm" | "es_de")
    )
}

/// A finished PBP export has no reversal engine: the only journalled
/// recovery is for a publication that was interrupted. Said plainly instead
/// of offering an Undo that would do nothing.
const PBP_NO_UNDO: &str = "EmuWiz does not offer Undo for a PBP export. It only made a new playing copy and a receipt beside it; your original discs were kept and nothing else was changed, so there is nothing to put back. EmuWiz has no checked way to remove the finished copy for you. An export that was interrupted is handled under Review recovery records.";

const MAME_UNDO_INTRO: &str = "Undo puts back what this arcade rebuild or repair changed. Your source archives are not touched. Each file is checked again first; anything that changed since is left alone and reported.";
const RETRODECK_UNDO_INTRO: &str = "EmuWiz undoes this RetroDECK export as one operation: its links and the game-list entries it added. If ES-DE has changed the list since, only the entries EmuWiz added and nobody changed are removed; an entry changed since stays, with the links it needs, and the rest of the list is left as it is. Original games are never touched.";
const RETRODECK_NEEDS_RECOVERY: &str = "This RetroDECK export did not finish cleanly, so Undo is not offered here: open Build Playing Library › RetroDECK History and Recovery to review it. Nothing has been changed.";
/// A RetroDECK export is one combined operation (links and its game list),
/// marked on its journal before anything is applied.
fn is_retrodeck_export(transaction: &RenameTransaction) -> bool {
    transaction
        .unknown
        .keys()
        .any(|key| key.starts_with("retrodeck_"))
}
const MAME_UNDO_NOT_NOW: &str = "Undo could not be opened: another arcade job is running, or nothing this rebuild made is left to reverse. Nothing was changed.";
const ORGANISATION_UNDO_RECHECK: &str = "Each file is checked again before it is moved back; anything that changed since is left alone and reported.";
const ORGANISATION_UNDO_BUSY: &str = "Another organise or rename job is still running. Undo can start when it has finished; nothing was changed.";

pub(super) const NO_OPERATIONS_BUT_OTHERS: &str =
    "No renames, repairs or organise operations yet. Other changes are listed below.";

/// What the sections below the operations list say, known before the
/// "nothing yet" card is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OtherSections {
    None,
    HaveEntries,
    NotKnownYet,
}

fn other_sections(versions_known: bool, versions: bool, titles: bool) -> OtherSections {
    if titles || (versions_known && versions) {
        OtherSections::HaveEntries
    } else if !versions_known {
        OtherSections::NotKnownYet
    } else {
        OtherSections::None
    }
}

/// Why the row list is empty, so each cause gets its own words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EmptyCause {
    NoHistory,
    NoUndoable,
    NoFailed,
    NoMatches,
    NoGameHistory,
}

/// The entries to show, in order, and why the list is empty if it is.
pub(super) fn filter_entries<'a>(
    entries: &'a [HistoryEntry],
    state: &HistoryViewState,
    game: Option<i64>,
) -> Result<Vec<&'a HistoryEntry>, EmptyCause> {
    if entries.is_empty() {
        return Err(EmptyCause::NoHistory);
    }
    let scoped: Vec<&HistoryEntry> = entries
        .iter()
        .filter(|entry| game.is_none_or(|id| entry.games.iter().any(|g| g.id == id)))
        .collect();
    if scoped.is_empty() {
        return Err(EmptyCause::NoGameHistory);
    }
    let needle = state.search.trim().to_lowercase();
    let since = state.days.map(|days| {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |now| now.as_secs());
        now.saturating_sub(days * 24 * 60 * 60)
    });
    let narrowed: Vec<&HistoryEntry> = scoped
        .into_iter()
        .filter(|entry| match state.status {
            StatusFilter::All => true,
            StatusFilter::UndoAvailable => entry.undo == UndoStatus::Available,
            StatusFilter::Completed => entry.outcome == Outcome::Completed,
            StatusFilter::Failed => matches!(
                entry.outcome,
                Outcome::Failed
                    | Outcome::StoppedPartway { .. }
                    | Outcome::PartlyPutBack { .. }
                    | Outcome::UndoUnfinished { .. }
                    | Outcome::NeedsAttention
            ),
        })
        .filter(|entry| state.family.is_none_or(|family| entry.family == family))
        .filter(|entry| {
            let wanted = state.system.as_ref();
            wanted.is_none_or(|system| entry.systems.contains(system))
        })
        // One whose time is not recorded is not said to be recent.
        .filter(|entry| since.is_none_or(|since| entry.when.is_some_and(|at| at >= since)))
        .filter(|entry| {
            needle.is_empty()
                || entry.summary.to_lowercase().contains(&needle)
                || entry
                    .target
                    .as_deref()
                    .is_some_and(|t| t.to_lowercase().contains(&needle))
                || entry
                    .games
                    .iter()
                    .any(|g| g.title.to_lowercase().contains(&needle))
                || entry.family.label().to_lowercase().contains(&needle)
                || (entry.family == Family::VerificationRename
                    && entry.names.hold(&entry.transaction, &needle))
        })
        .collect();
    if narrowed.is_empty() {
        let others = (state.family.is_some() && state.family != state.kind.family())
            || state.system.is_some()
            || state.days.is_some()
            || !needle.is_empty();
        return Err(match (state.status, others) {
            (StatusFilter::UndoAvailable, false) => EmptyCause::NoUndoable,
            (StatusFilter::Failed, false) => EmptyCause::NoFailed,
            _ => EmptyCause::NoMatches,
        });
    }
    Ok(narrowed)
}

pub(super) fn empty_copy(cause: EmptyCause) -> (&'static str, &'static str) {
    match cause {
        EmptyCause::NoHistory => (
            "No history yet",
            "When EmuWiz renames, repairs, rebuilds or organises something, the record appears here.",
        ),
        EmptyCause::NoUndoable => (
            "No undoable operations",
            "Nothing recorded can currently be undone. Undone or unfinished-but-empty operations are not offered.",
        ),
        EmptyCause::NoFailed => (
            "No failed operations",
            "Every recorded operation completed or was undone.",
        ),
        EmptyCause::NoMatches => (
            "No entries match these filters",
            "Clear the search or the filters to see the rest of your history.",
        ),
        EmptyCause::NoGameHistory => (
            "No history for this game",
            "No receipt records a path that exactly matches this game. Other history may still exist; show all history to see it.",
        ),
    }
}

// --------------------------------------------------------- undo preview

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Blocker {
    OutputChanged(String),
    /// The drive has another number now, and nothing proves it is the same.
    DriveUnproven(String, &'static str),
    OutputMissing(String),
    OriginalPathOccupied(String),
    WorkflowOwned(String),
}

impl Blocker {
    pub(super) fn describe(&self) -> String {
        match self {
            Self::WorkflowOwned(reason) => reason.clone(),
            Self::OutputChanged(name) => {
                format!("The output has changed since the operation: {name}.")
            }
            Self::DriveUnproven(name, reason) => format!("{name}: {reason}."),
            Self::OutputMissing(name) => {
                format!("The destination no longer exists: {name}.")
            }
            Self::OriginalPathOccupied(name) => {
                format!("Something now exists where the original would be restored: {name}.")
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct UndoPreview {
    pub operation: String,
    pub target: Option<String>,
    pub will_change: Vec<String>,
    pub receipt: String,
    pub checked: usize,
    pub not_checked: usize,
    pub blockers: Vec<Blocker>,
    pub warnings: Vec<String>,
}

impl UndoPreview {
    pub(super) fn safe(&self) -> bool {
        self.blockers.is_empty()
    }

    /// The plain reason Undo is unavailable, if the preview found one.
    pub(super) fn unavailable_because(&self) -> Option<String> {
        let first = self.blockers.first()?;
        Some(
            match first {
                Blocker::WorkflowOwned(_) => "Undo requires the workflow that owns this operation.",
                Blocker::OutputChanged(_) => "Undo is unavailable because the output has changed.",
                Blocker::DriveUnproven(..) => {
                    "Undo is unavailable because EmuWiz cannot prove that this is the same drive."
                }
                Blocker::OutputMissing(_) => {
                    "Undo is unavailable because the destination no longer exists."
                }
                Blocker::OriginalPathOccupied(_) => {
                    "Undo is unavailable because something now exists at the original location."
                }
            }
            .into(),
        )
    }
}

fn identity_still_matches(expected: &ObjectIdentity, path: &Path) -> bool {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return false;
    };
    let kind = if metadata.file_type().is_symlink() {
        ObjectKind::Symlink
    } else if metadata.file_type().is_file() {
        ObjectKind::RegularFile
    } else {
        ObjectKind::Other
    };
    if kind != expected.kind || metadata.len() != expected.size_bytes {
        return false;
    }
    use std::os::unix::fs::MetadataExt;
    metadata.mtime() == expected.modified_unix
        && metadata.ino() == expected.ino
        && metadata.dev() == expected.dev
}

fn check_entry(
    entry: &TransactionEntry,
    traded: &std::collections::HashSet<&Path>,
    blockers: &mut Vec<Blocker>,
) {
    let name = file_name(&entry.destination_path);
    match &entry.operation {
        TransactionOperation::RenameMove | TransactionOperation::ReplaceExisting { .. } => {
            if std::fs::symlink_metadata(&entry.destination_path).is_err() {
                blockers.push(Blocker::OutputMissing(name));
                return;
            }
            // A save that was played since goes back with its game or holds it;
            // which one, the look at its saves says (`UndoSaveOutlook`).
            let save = entry
                .unknown
                .contains_key(archivefs_core::dat::rom_organisation::game_rename::SAVE_ENTRY_KEY);
            if !save && !identity_still_matches(&entry.identity, &entry.destination_path) {
                blockers.push(
                    match archivefs_core::dat::rename_apply::unproven_drive(entry) {
                        Some(reason) => Blocker::DriveUnproven(name, reason),
                        None => Blocker::OutputChanged(name),
                    },
                );
                return;
            }
            // In a swap of names the old name now holds another game of the
            // same swap, which Undo moves back first.
            if matches!(entry.operation, TransactionOperation::RenameMove)
                && !traded.contains(entry.source_path.as_path())
                && std::fs::symlink_metadata(&entry.source_path).is_ok()
            {
                blockers.push(Blocker::OriginalPathOccupied(file_name(&entry.source_path)));
            }
        }
        TransactionOperation::CreateSymlink {
            expected_target, ..
        } => match std::fs::read_link(&entry.destination_path) {
            Err(_) => blockers.push(Blocker::OutputMissing(name)),
            Ok(target) if &target != expected_target => {
                blockers.push(Blocker::OutputChanged(name));
            }
            Ok(_) => {
                let owned = entry.created_link_identity();
                let current = archivefs_core::dat::rename_apply::identity::capture_identity(
                    &entry.destination_path,
                )
                .ok();
                if !matches!((owned, current), (Some(expected), Some(actual))
                    if archivefs_core::dat::rename_apply::identity::identity_matches(&expected, &actual))
                {
                    blockers.push(Blocker::OutputChanged(name));
                }
            }
        },
        TransactionOperation::CreateCopy { .. } => {
            match archivefs_core::dat::rename_apply::capture_identity(&entry.destination_path) {
                Ok(actual)
                    if archivefs_core::dat::rename_apply::copy::destination_matches(
                        entry, &actual,
                    ) => {}
                Ok(_) => blockers.push(Blocker::OutputChanged(name)),
                Err(_) => blockers.push(Blocker::OutputMissing(name)),
            }
        }
        TransactionOperation::CreateHardlink { .. } => {
            if std::fs::symlink_metadata(&entry.destination_path).is_err() {
                blockers.push(Blocker::OutputMissing(name));
            }
        }
    }
}

const FOLLOW_LINES_SHOWN: usize = 200;

/// Said by the preview and the confirmation of a bulk rename's Undo.
const STAY_RENAMED: &str = "cannot be put back now and will stay renamed";

/// A read-only, bounded look at whether undo still looks safe. It compares
/// recorded sizes, times and identities with what is on disk right now and
/// changes nothing. The backend repeats the full verification when undo runs,
/// and its refusal reason is shown if it declines.
pub(super) fn check_undo_safety(entry: &HistoryEntry) -> UndoPreview {
    use archivefs_core::dat::rom_organisation::game_rename::rename_group_of;
    // Undo itself starts with the numbers the drives have now.
    // A ring of swapped names is shown as the renames it amounts to; Undo
    // itself reads the journal as written and goes last step first.
    let netted =
        archivefs_core::dat::rom_organisation::swap_groups::netted_for_display(&entry.transaction);
    let transaction = &*archivefs_core::dat::rename_apply::with_numbers_now(&netted);
    let mut blockers = Vec::new();
    let known_owned = transaction
        .unknown
        .keys()
        .any(|key| key.starts_with("retrodeck_"));
    let ownership = entry
        .journal_dir
        .as_deref()
        .map(|dir| {
            archivefs_core::launch::es_de_publish::operation::is_coordinated(dir, transaction)
        })
        .unwrap_or(Ok(known_owned));
    match ownership {
        // A completed combined operation is undone here through its own
        // restore, which repeats every check; anything else needs recovery.
        Ok(true)
            if entry.retrodeck_phase
                == Some(archivefs_core::launch::es_de_publish::operation::Phase::Completed) => {}
        Ok(true) => blockers.push(Blocker::WorkflowOwned(RETRODECK_NEEDS_RECOVERY.into())),
        Err(error) => blockers.push(Blocker::WorkflowOwned(format!(
            "Receipt ownership is unavailable; preserve evidence and review before Undo: {error}"
        ))),
        Ok(false) => {}
    }
    let traded: std::collections::HashSet<&Path> = if matches!(netted, std::borrow::Cow::Owned(_)) {
        transaction
            .entries
            .iter()
            .map(|item| item.destination_path.as_path())
            .collect()
    } else {
        Default::default()
    };
    let mut checked = 0;
    for item in transaction
        .entries
        .iter()
        .filter(|item| {
            if entry.source == Source::DuplicateQuarantine {
                super::duplicate_undo::needs_restore(item)
            } else {
                item.state == EntryState::Applied
            }
        })
        .take(MAX_EVIDENCE_ENTRIES)
    {
        check_entry(item, &traded, &mut blockers);
        checked += 1;
    }
    let applied = if entry.source == Source::DuplicateQuarantine {
        transaction
            .entries
            .iter()
            .filter(|item| super::duplicate_undo::needs_restore(item))
            .count()
    } else if rename_group_of(transaction).is_some()
        || transaction.state == TransactionState::RollbackFailed
    {
        // A file whose Undo did not finish is still renamed and tried again.
        transaction
            .entries
            .iter()
            .filter(|item| matches!(item.state, EntryState::Applied | EntryState::RollbackFailed))
            .count()
    } else {
        applied_count(transaction)
    };
    let not_checked = applied.saturating_sub(checked);
    let mut warnings = Vec::new();
    // Renames are separate files: one that cannot go back does not stop Undo
    // for the rest, in a bulk rename or in a single one.
    let separate = rename_group_of(transaction).is_some()
        || (entry.source == Source::CanonicalOrganisation
            && archivefs_core::dat::rom_organisation::is_organisation_transaction(transaction)
            && transaction
                .entries
                .iter()
                .all(|item| item.operation == TransactionOperation::RenameMove));
    let owned = blockers
        .iter()
        .any(|blocker| matches!(blocker, Blocker::WorkflowOwned(_)));
    // A retry is always offered: it re-checks each file, changes nothing it
    // cannot, and says why.
    let retry = transaction.state == TransactionState::RollbackFailed;
    if separate && !owned && !blockers.is_empty() && (retry || blockers.len() < checked) {
        // Only the first items are looked at, so there may be more.
        warnings.push(format!(
            "{}{} {STAY_RENAMED}; the others are put back.",
            if not_checked > 0 { "At least " } else { "" },
            plural(blockers.len(), "file", "files"),
        ));
        warnings.extend(blockers.drain(..).take(5).map(|blocker| blocker.describe()));
    }
    if not_checked > 0 {
        warnings.push(format!(
            "{} not checked here; they are fully re-verified when you undo.",
            plural(not_checked, "item was", "items were")
        ));
    }
    if !matches!(entry.undo, UndoStatus::Available) {
        warnings.push(format!("Receipt status: {}.", entry.undo.label()));
    }
    let will_change = match entry.source {
        Source::Recompression => vec![
            "Check the original is back at its place, moving it back from the recoverable folder if it was moved.".into(),
            "Only then remove the RVZ copy. If the original cannot be proven, the RVZ is kept.".into(),
        ],
        Source::PbpExport => vec!["The original discs are retained. This journey does not offer Undo of the derived PBP.".into()],
        Source::DuplicateQuarantine => vec![format!(
            "Restore {} from quarantine to {}.",
            plural(applied, "file", "files"),
            "their original locations"
        )],
        Source::PlayingLibrary => vec![format!(
            "Remove {} the Playing Library created. Your original games are not touched.",
            plural(applied, "link", "links")
        )],
        Source::MameInternalRepair => vec!["Move the created MAME copies into their private recovery staging slots. Original source files are retained.".into()],
        Source::MameReconstruction => vec![
            if super::mame_reconstruction::is_replacement(transaction) {
                "Put the original archive back. The rebuilt set is kept in EmuWiz's recovery folder; your source archives are not touched."
            } else {
                "Remove the reconstructed MAME set. Your source archives are not touched."
            }
            .into(),
        ],
        Source::CanonicalOrganisation => vec![format!(
            "Put {} back at the original name or location.",
            plural(applied, "file", "files")
        )],
    };
    UndoPreview {
        operation: entry.summary.clone(),
        target: entry.target.clone(),
        will_change,
        receipt: format!("Journal receipt {}", entry.transaction_id),
        checked,
        not_checked,
        blockers,
        warnings,
    }
}

// ------------------------------------------------------------- formatting

/// `2026-10-07 14:03 UTC` from Unix seconds. UTC is stated because the
/// receipt records no time zone.
pub(super) fn format_time(unix: u64) -> String {
    let secs = i64::try_from(unix).unwrap_or(i64::MAX);
    match time::OffsetDateTime::from_unix_timestamp(secs) {
        Ok(moment) => format!(
            "{:04}-{:02}-{:02} {:02}:{:02} UTC",
            moment.year(),
            u8::from(moment.month()),
            moment.day(),
            moment.hour(),
            moment.minute()
        ),
        Err(_) => "an unrecorded time".into(),
    }
}

/// A stable fingerprint of what the page would show, with no filesystem access.
pub(super) fn fingerprint(sources: &HistorySources<'_>, library_games: usize) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    library_games.hash(&mut hasher);
    (
        sources.quarantine.len(),
        sources.playing_library.len(),
        sources.organisation.len(),
        sources.mame.len(),
        sources.evidence.len(),
    )
        .hash(&mut hasher);
    for item in sources.evidence {
        item.file.hash(&mut hasher);
        item.status.title().hash(&mut hasher);
    }
    let mut add = |transaction: &RenameTransaction| {
        transaction.transaction_id.hash(&mut hasher);
        std::mem::discriminant(&transaction.state).hash(&mut hasher);
        transaction.entries.len().hash(&mut hasher);
    };
    for record in sources.quarantine {
        add(&record.transaction);
    }
    for transaction in sources
        .playing_library
        .iter()
        .chain(sources.organisation)
        .chain(sources.mame)
    {
        add(transaction);
    }
    hasher.finish()
}

// ------------------------------------------------------------------ page

impl super::App {
    pub(super) fn history(&mut self, ui: &mut egui::Ui) {
        let whole_page = self.router.current.game().is_none();
        super::frame_watch::timed("history: list", || self.refresh_history_model());
        self.history_follow
            .poll(ui.ctx(), &mut self.history_view.entries);
        use super::history_still::mark;
        if whole_page {
            self.history_kind_choice(ui);
            if self.history_of_kind(ui) {
                return;
            }
        } else if self.history_view.kind != Default::default() {
            self.history_view.kind = Default::default();
            self.history_view.family = None;
        }
        // One kind was chosen: only the operations list follows.
        let every_kind = self.history_view.kind == Default::default();
        if whole_page && every_kind {
            mark(ui, "put back");
            super::history_system_choices::show_put_back(ui, self);
            mark(ui, "picture repairs");
            self.repair_notes.show_history(ui);
            mark(ui, "newest");
            self.newest_changes(ui);
        }
        if every_kind {
            mark(ui, "clean-ups");
            super::library_cleanup_ui::history_section(ui);
            mark(ui, "protection");
            self.organisation
                .r2
                .show(ui, self.canonical_organisation.r2_selection(), true);
        }
        if std::mem::take(&mut self.organisation.r2.refresh_list) {
            // Read again by the next Preview, on its worker: never here.
            self.canonical_organisation.mark_sources_not_scanned();
        }
        let game_path = self
            .router
            .current
            .game()
            .and_then(|id| self.library.game(id))
            .map(|g| g.archive.absolute_path.clone());
        mark(ui, "imports");
        if every_kind
            && self
                .discovery_import_history
                .show(ui, None, false, game_path.as_deref())
        {
            self.load(false);
            if let Some(w) = &mut self.native_workflows {
                w.refresh_after_discovery_undo(ui.ctx().clone());
            }
        }
        if let Some(notice) = self.history_view.notice.clone() {
            ui.colored_label(ui.visuals().warn_fg_color, notice);
        }
        // Result of the last linked-library Undo's game-list half.
        if self.playing_library_job.is_none()
            && let Some(summary) = self.playing_library.esde_undo_summary()
        {
            ui.label(summary);
        }
        // Library-database restore receipts: the same records and the same
        // executors as the full History window, gated on this window's own
        // catalogue writers (a load or scan, the Database status upgrade).
        // Any running background job counts: several of them (forget
        // missing, MAME evidence refresh, RomM, repair) write the catalogue
        // on their own workers, and refusing a few extra cases is cheaper
        // than listing them.
        let database_busy = self.load_job.is_some()
            || self.tools.database.upgrading()
            || self.tools.homebrew_browser.changing_library()
            || self.activity.running() > 0;
        mark(ui, "database");
        if every_kind && self.database_recovery.show(ui, database_busy) {
            // The live database file was replaced; the library in memory is
            // stale.
            self.load(false);
        }
        let has_database_recovery = self.database_recovery.has_records();
        mark(ui, "conversions");
        let has_conversion_records =
            every_kind && super::wiiu_disc::show_conversion_history(ui, game_path.as_deref());
        let scoped_game = match &self.router.current {
            Route::Task {
                section: Section::History,
                game,
            } => Some(*game),
            _ => None,
        };
        let trainer_scope_available = scoped_game.is_none() || game_path.is_some();
        let has_trainer_history = trainer_scope_available
            && self
                .native_workflows
                .get_or_insert_with(|| {
                    Box::new(super::native_workflows::NativeWorkflows::new(
                        ui.ctx().clone(),
                    ))
                })
                .prepare_scummvm_trainer_history(ui.ctx(), game_path.as_deref());
        let has_bezel_history = self
            .native_workflows
            .get_or_insert_with(|| {
                Box::new(super::native_workflows::NativeWorkflows::new(
                    ui.ctx().clone(),
                ))
            })
            .prepare_bezel_history(ui.ctx(), scoped_game.is_none());
        let has_cheat_history = self
            .native_workflows
            .as_ref()
            .is_some_and(|w| w.has_cheat_history());
        let has_undo_activity = self
            .native_workflows
            .as_ref()
            .is_some_and(|w| w.has_undo_activity());
        // Resolve completed loads before deciding whether history is empty.
        // Starting a load also makes its pending outcome distinct from empty.
        self.duckstation_history.poll();
        self.duckstation_history.ensure_fresh(ui.ctx(), false);
        self.retroarch_cheat_history.poll(ui.ctx());
        self.retroarch_cheat_history.ensure_fresh(ui.ctx(), false);
        self.link_repair_history.poll(ui.ctx());
        self.link_repair_history.ensure_fresh(ui.ctx(), false);

        // Above the operations list, which can be many screens long.
        mark(ui, "titles");
        if scoped_game.is_none() && every_kind {
            self.title_changes_section(ui);
        }
        mark(ui, "operations");
        ui.label("This is a record of what EmuWiz did earlier. It is history, not the current state of your files. Browsing it changes nothing.");
        if let Some(error) = self.repair_history_failed.clone() {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    format!("{RENAME_HISTORY_NOT_READ} ({error})"),
                );
                if ui.button("Try again").clicked() {
                    self.repair_history_failed = None;
                    if !self.send(0, super::Command::LoadRepairHistory) {
                        self.repair_history_failed =
                            Some("the rename history could not be asked for".into());
                    }
                }
            });
        } else if !self.repair_history_read {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.weak(CHECKING_RENAME_HISTORY);
            });
        }
        self.look_again_at_unanswered_journals();

        let mut go: Option<Route> = None;
        let mut select_organisation: Option<String> = None;
        self.history_follow.show(ui);
        let mut view = std::mem::take(&mut self.history_view);

        if let Some(game_id) = scoped_game {
            ui.horizontal_wrapped(|ui| {
                let title = self
                    .library
                    .game(game_id)
                    .map_or_else(|| "this game".to_string(), |game| game.title.clone());
                ui.strong(format!("Showing only history recorded for {title}"));
                if ui.button("Show all history").clicked() {
                    go = Some(Route::Section(Section::History));
                }
            });
        }

        let find = view.find.take();
        if let Some(id) = &find {
            view.bring_in(id);
        }
        if !view.entries.is_empty() {
            show_filters(ui, &mut view);
        }

        let result = filter_entries(&view.entries, &view, scoped_game);
        let other_sections_say = if scoped_game.is_some() {
            OtherSections::None
        } else {
            let (known, versions) = self
                .review
                .history_emulator_versions
                .known_entries(ui.ctx());
            let titles = self.title_history.has_entries();
            other_sections(known && self.title_history.known(), versions, titles)
        };
        match result {
            Err(EmptyCause::NoGameHistory) if has_trainer_history || has_bezel_history => {}
            Err(EmptyCause::NoHistory)
                if has_cheat_history
                    || has_undo_activity
                    || has_database_recovery
                    || self.repair_notes.has_entries()
                    || has_bezel_history
                    || has_trainer_history
                    || self.duckstation_history.is_loading()
                    || !self.duckstation_history.operations().is_empty()
                    || self.retroarch_cheat_history.is_loading()
                    || !self.retroarch_cheat_history.is_empty()
                    || self.link_repair_history.is_loading()
                    || !self.link_repair_history.is_empty()
                    || self.discovery_import_history.has_records()
                    || self.organisation.r2.has_state()
                    || has_conversion_records => {}
            // Not "no history" before the rename history has answered.
            Err(EmptyCause::NoHistory)
                if !self.repair_history_read || self.repair_history_failed.is_some() => {}
            // The card only when no section has anything: another section's
            // entries (installed versions, title changes) are listed below.
            Err(EmptyCause::NoHistory) if other_sections_say == OtherSections::NotKnownYet => {}
            Err(EmptyCause::NoHistory) if other_sections_say == OtherSections::HaveEntries => {
                ui.label(NO_OPERATIONS_BUT_OTHERS);
            }
            Err(cause) => {
                let (title, body) = empty_copy(cause);
                super::imagery::empty_state(
                    ui,
                    &mut self.imagery,
                    super::imagery::EmptyArt::Mascot,
                    title,
                    body,
                    None,
                );
                if cause == EmptyCause::NoMatches && ui.button("Clear filters").clicked() {
                    view.clear_filters();
                }
            }
            Ok(rows) => {
                let limit = view.shown.max(PAGE_SIZE);
                let total = rows.len();
                let mut preview_request: Option<String> = None;
                let mut undo_request: Option<String> = None;
                let mut shown = view.shown;
                // The conversion, import and trainer sections share this page, so
                // the rows must keep enough height to stay readable.
                // Drawn straight into the page, which scrolls as a whole: a
                // list with its own small scroll area hid each row's Undo
                // (sandbox pass 2026-12-04).
                ui.scope(|ui| {
                    for entry in rows.iter().take(limit) {
                        mark(ui, ("operation", &entry.transaction_id));
                        if find.as_ref() == Some(&entry.transaction_id) {
                            ui.scroll_to_cursor(Some(egui::Align::TOP));
                        }
                        show_row(
                            ui,
                            entry,
                            &view,
                            &self.activity,
                            self.playing_library_job.is_some(),
                            HistoryRowRequests {
                                go: &mut go,
                                select_organisation: &mut select_organisation,
                                preview: &mut preview_request,
                                undo: &mut undo_request,
                            },
                        );
                    }
                    if total > limit {
                        ui.label(format!("Showing {limit} of {total}."));
                        if ui.button("Show more").clicked() {
                            shown = limit + PAGE_SIZE;
                        }
                    }
                });
                view.shown = shown;
                if let Some(id) = preview_request
                    && let Some(entry) = view.entries.iter().find(|e| e.transaction_id == id)
                {
                    // Read off the window thread, read-only, bounded - never
                    // during paint.
                    let _ = entry;
                    view.previews.remove(&id);
                    view.save_outlooks.remove(&id);
                    view.confirm_undo = None;
                    view.request_check(&id);
                }
                if let Some(id) = undo_request {
                    let mame = &mut self.organisation.mame_reconstruction;
                    if mame.history.iter().any(|t| t.transaction_id == id)
                        && !mame.begin_history_undo(&id)
                    {
                        view.notice = Some(MAME_UNDO_NOT_NOW.into());
                    } else {
                        view.notice = None;
                        // The confirm box says what happens now, not what the
                        // preview found earlier: things may have changed since.
                        if view.entries.iter().any(|e| {
                            e.transaction_id == id && e.source == Source::CanonicalOrganisation
                        }) {
                            view.request_check(&id);
                        }
                        view.confirm_undo = Some(id);
                    }
                }
            }
        }

        mark(ui, "after the operations");
        // DuckStation cheat operations: one row each, deep-linked to the
        // Cheats workflow that owns the single Undo.
        let mut refresh = false;
        if every_kind
            && let Some(route) = super::history_duckstation::show(
                ui,
                self.duckstation_history.operations(),
                &self.library,
                self.duckstation_history.is_loading(),
                &mut refresh,
            )
        {
            go = Some(self.open_duckstation_undo(route));
        }
        if refresh {
            self.duckstation_history.ensure_fresh(ui.ctx(), true);
        }

        // RetroArch cheat files (Cheat Finder): Undo runs here, through the
        // existing exact-match rollback.
        if scoped_game.is_none() && every_kind {
            self.retroarch_cheat_history.show(ui);
            // Link repairs: the same receipts and Undo as the Repair links
            // screen.
            self.link_repair_history.show(ui);
            // Save restores: the Saves page's own receipts and Undo job.
            mark(ui, "save restores");
            super::history_save_restores::show(ui, self);
            mark(ui, "system choices");
            // System choices: the library's own assignment history, undone
            // by the Review identity page's own actions.
            super::history_system_choices::show(ui, self);
            // Playlist repairs: one entry for each, with its own Undo.
            mark(ui, "playlists");
            super::playlist_repair_card::history_section(ui);
            mark(ui, "emulator versions");
            if let Some(route) = super::history_emulator_versions::show(ui, self) {
                go = Some(route);
            }
            super::history_removed_catalogues::show(ui, self);
        }

        if scoped_game.is_none() && every_kind {
            let open_cheats = self
                .native_workflows
                .as_ref()
                .is_some_and(|workflows| workflows.show_cheat_history(ui));
            if open_cheats {
                go = Some(Route::Section(Section::Mods));
            }
            if let Some(workflows) = self.native_workflows.as_mut() {
                workflows.show_interrupted_installs(ui);
            }
            // Gold records carry no game, so like cheat activity this is global.
            if let Some(workflows) = self.native_workflows.as_ref() {
                workflows.show_undo_activity(ui);
            }
        }

        // Specialised record types (ScummVM trainers, bezels) share one fold
        // instead of each getting its own prominent section. It starts open so
        // these records are never hidden; the player can fold it away.
        mark(ui, "specialised");
        if every_kind && let Some(workflows) = self.native_workflows.as_mut() {
            egui::CollapsingHeader::new("Specialised records (ScummVM trainers, bezels)")
                .default_open(true)
                .show(ui, |ui| {
                    if trainer_scope_available {
                        workflows.show_scummvm_trainer_history(ui, game_path.as_deref());
                    }
                    workflows.show_bezel_history(ui, scoped_game.is_none());
                });
        }

        // Keep recovery navigation after the existing receipts so opening
        // History preserves the space available for their outcomes and Undo.
        if crate::ui::components::action_button(
            ui,
            "Review recovery records",
            crate::ui::components::ActionStyle::Secondary,
            true,
        )
        .on_hover_text("Open the journal recovery view to review interrupted changes and unreadable-record warnings. Opening the page does not approve Undo.")
        .clicked()
        {
            go = Some(self.open_recovery_history());
        }

        if let Some(id) = view.confirm_undo.clone() {
            let repair_index = self
                .repair_history
                .iter()
                .position(|record| record.transaction.transaction_id == id);
            // Only an export marked with its front end is undone here
            // (see `undoes_here_as_plain_links`).
            let library_index = self.playing_library_history.iter().position(|transaction| {
                transaction.transaction_id == id
                    && (undoes_here_as_plain_links(transaction) || is_retrodeck_export(transaction))
            });
            let retrodeck = library_index
                .and_then(|index| self.playing_library_history.get(index))
                .is_some_and(is_retrodeck_export);
            // The same plan the Undo carries out, read-only, prepared in the
            // background so storage that stalls cannot freeze this window.
            if let Some(index) = library_index
                && self.playing_library.undo_review_for(&id).is_none()
                && !view.game_list_requested.contains(&id)
            {
                view.game_list_requested.insert(id.clone());
                let transaction = self.playing_library_history[index].clone();
                self.request_undo_preview(
                    if retrodeck {
                        crate::playing_library_page::UndoTarget::RetroDeck
                    } else {
                        crate::playing_library_page::UndoTarget::Linked
                    },
                    Some(transaction),
                );
            }
            let game_list = library_index
                .and_then(|_| self.playing_library.undo_review_for(&id))
                .cloned();
            let recompress = self
                .canonical_organisation_history
                .iter()
                .any(|transaction| {
                    transaction.transaction_id == id
                        && archivefs_core::lossless_recompress::is_lossless_recompress_output(
                            transaction,
                        )
                });
            if recompress {
                let mut confirmed = false;
                let mut cancelled = false;
                let busy = self.storage.recompress.job.is_some()
                    || self.storage.recompress.undo_job.is_some();
                crate::ui::components::centered_window("Confirm undo")
                    .collapsible(false)
                    .resizable(false)
                    .show(ui.ctx(), |ui| {
                        ui.label(super::storage_recompress::UNDO_CONFIRM);
                        if busy {
                            ui.label("Another conversion or Undo is still running. This one can start when it has finished.");
                        }
                        confirmed = ui
                            .add_enabled(!busy, egui::Button::new("Undo this conversion"))
                            .clicked();
                        cancelled = ui.button("Cancel").clicked();
                    });
                if confirmed {
                    view.confirm_undo = None;
                    self.history_view = view;
                    self.start_recompress_undo_for(None, id);
                    return;
                }
                if cancelled {
                    view.confirm_undo = None;
                }
            } else if repair_index.is_some() || library_index.is_some() {
                let mut confirmed = false;
                let mut cancelled = false;
                let mut recheck = false;
                egui::Window::new("Confirm undo")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .default_width(560.0)
                .show(ui.ctx(), |ui| {
                    ui.label(if retrodeck {
                        RETRODECK_UNDO_INTRO
                    } else if library_index.is_some() {
                        "EmuWiz will re-verify each recorded link object before moving it to a hidden Undo tombstone. Replaced or changed links will be refused; original ROMs remain untouched."
                    } else {
                        "EmuWiz will re-verify the quarantined files and restore them to their original locations. If anything changed unexpectedly it will refuse and tell you why."
                    });
                    // Preview of the game-list half: what goes, what stays.
                    use crate::playing_library_page::UndoReviewState;
                    let game_list_blocked = match &game_list {
                        Some(UndoReviewState::Ready { text: Ok(preview), not_checked, .. }) => {
                            ui.label(preview);
                            if *not_checked {
                                ui.colored_label(
                                    ui.visuals().warn_fg_color,
                                    crate::playing_library_page::UNDO_PREVIEW_NOT_CHECKED,
                                );
                                if ui.button("Recheck").clicked() {
                                    recheck = true;
                                }
                            }
                            false
                        }
                        Some(UndoReviewState::Ready { text: Err(error), .. }) => {
                            ui.colored_label(ui.visuals().warn_fg_color, error.clone());
                            if ui.button("Recheck").clicked() {
                                recheck = true;
                            }
                            true
                        }
                        Some(UndoReviewState::Preparing) => {
                            ui.horizontal_wrapped(|ui| {
                                ui.spinner();
                                ui.label(crate::playing_library_page::UNDO_PREVIEW_PREPARING);
                            });
                            ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
                            true
                        }
                        // A library Undo is offered only once its preview is
                        // ready; if it was closed elsewhere, ask again here.
                        None if library_index.is_some() => {
                            if ui.button("Check again").clicked() {
                                recheck = true;
                            }
                            true
                        }
                        None => false,
                    };
                    let undo_running = self.undo_job.is_some();
                    if undo_running {
                        ui.label("Another Undo is still running. This one can start when it has finished.");
                    }
                    if ui.add_enabled(
                        self.playing_library_job.is_none() && !undo_running && !game_list_blocked,
                        egui::Button::new(if library_index.is_some() { "Undo these links" } else { "Undo this repair" }),
                    ).clicked() {
                        confirmed = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancelled = true;
                    }
                });
                if recheck && let Some(index) = library_index {
                    let transaction = self.playing_library_history[index].clone();
                    self.request_undo_preview(
                        if retrodeck {
                            crate::playing_library_page::UndoTarget::RetroDeck
                        } else {
                            crate::playing_library_page::UndoTarget::Linked
                        },
                        Some(transaction),
                    );
                }
                if confirmed {
                    if self.playing_library_job.is_some() {
                        view.confirm_undo = None;
                        self.history_view = view;
                        return;
                    }
                    view.confirm_undo = None;
                    view.game_list_requested.remove(&id);
                    self.undo_confirm = None;
                    self.history_view = view;
                    if repair_index.is_some() {
                        self.undo_quarantine(&id);
                    } else if let Some(index) = library_index
                        && let Some(transaction) = self.playing_library_history.get(index).cloned()
                    {
                        if retrodeck {
                            self.playing_library.select_retrodeck_receipt(&id);
                            self.start_playing_library_job(
                                super::PlayingLibraryJobKind::RollbackRetroDeck,
                            );
                        } else {
                            self.playing_library
                                .load_generic_history_receipt(transaction);
                            self.start_playing_library_job(super::PlayingLibraryJobKind::Rollback);
                        }
                        if let Some(job) = self.playing_library_job.as_ref() {
                            self.history_view.undo_attempts.insert(id.clone(), job.id);
                        }
                    }
                    return;
                }
                if cancelled {
                    view.confirm_undo = None;
                    view.game_list_requested.remove(&id);
                    if self.playing_library.undo_review_for(&id).is_some() {
                        self.cancel_undo_preview();
                    }
                }
            }
        }
        if let Some(id) = view.confirm_undo.clone()
            && let Some(transaction) = self
                .organisation
                .mame_reconstruction
                .history
                .iter()
                .find(|transaction| transaction.transaction_id == id)
                .cloned()
        {
            let mame = &mut self.organisation.mame_reconstruction;
            let mut open = true;
            egui::Window::new("Confirm undo")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .default_width(560.0)
                .show(ui.ctx(), |ui| {
                    ui.label(MAME_UNDO_INTRO);
                    open = mame.show_history_undo(ui, &transaction);
                });
            if !open {
                view.confirm_undo = None;
                view.notice = mame.history_undo_result();
                // The journal state behind the row may have changed.
                view.built_for = None;
            }
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(200));
        }
        if let Some(id) = view.confirm_undo.clone()
            && let Some(transaction) = self
                .canonical_organisation_history
                .iter()
                .find(|transaction| {
                    transaction.transaction_id == id
                        && archivefs_core::dat::rom_organisation::is_organisation_transaction(
                            transaction,
                        )
                })
                .map(|step| {
                    view.entries
                        .iter()
                        .find(|entry| entry.transaction_id == step.transaction_id)
                        .map_or_else(|| step.clone(), |entry| entry.transaction.clone())
                })
        {
            let busy = self.canonical_organisation_job.is_some();
            let reading = self.history_follow.reading();
            let mut confirmed = false;
            let mut cancelled = false;
            let mut check_again = false;
            egui::Window::new("Confirm undo")
                .collapsible(false)
                .resizable(false)
                // In the middle of the page, wide enough for a file name.
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .default_width(560.0)
                .show(ui.ctx(), |ui| {
                    let checking = view.pending_checks.contains_key(&id);
                    let outlook = view.save_outlooks.get(&id);
                    if checking {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Checking what Undo would do now…");
                        });
                    } else {
                        match outlook {
                            // Only the games that really go back are named
                            // and counted; each held one says why.
                            Some(Ok(found)) => {
                                // Links and other files with no game: the
                                // check's own lines say what Undo does.
                                let will_change = view
                                    .previews
                                    .get(&id)
                                    .map(|preview| preview.will_change.clone())
                                    .unwrap_or_default();
                                for line in undo_outlook_lines(found, &will_change) {
                                    ui.label(line);
                                }
                                for held in &found.held {
                                    if let Some(older) = &held.in_the_way {
                                        open_folder_of(ui, older);
                                    }
                                }
                            }
                            Some(Err(refused)) => {
                                ui.label(format!("Undo would not run now: {refused}"));
                            }
                            None => {
                                ui.label(crate::rom_organisation_page::undo_confirmation_heading(
                                    &transaction,
                                ));
                            }
                        }
                    }
                    ui.collapsing("Details", |ui| {
                        ui.label(crate::rom_organisation_page::undo_confirmation_heading(
                            &transaction,
                        ));
                        for line in
                            crate::rom_organisation_page::undo_confirmation_lines(&transaction, 8)
                        {
                            ui.label(line);
                        }
                    });
                    let confirm_label = if checking {
                        Some(ORGANISATION_UNDO_CONFIRM.to_string())
                    } else {
                        confirm_button(outlook)
                    };
                    let entry = view.entries.iter().find(|entry| entry.transaction_id == id);
                    if let Some(line) =
                        undo_followers(entry.and_then(|entry| entry.playlists.as_deref()))
                    {
                        ui.label(line);
                    }
                    if entry.is_some_and(|entry| self.history_follow.not_known(entry)) {
                        ui.label(super::history_follow::NOT_KNOWN_FOR_UNDO);
                    }
                    for warning in view
                        .previews
                        .get(&id)
                        .into_iter()
                        .flat_map(|preview| &preview.warnings)
                        .filter(|warning| warning.contains(STAY_RENAMED))
                    {
                        ui.strong(warning);
                    }
                    ui.label(ORGANISATION_UNDO_RECHECK);
                    if busy {
                        ui.label(ORGANISATION_UNDO_BUSY);
                    }
                    // What goes back with the games is said in full, or the
                    // question is not put yet.
                    if reading {
                        ui.label(super::history_follow::READING_FOR_UNDO);
                    }
                    ui.horizontal(|ui| {
                        match &confirm_label {
                            Some(label) => {
                                if ui
                                    .add_enabled(
                                        !busy && !checking && !reading,
                                        egui::Button::new(label.as_str()),
                                    )
                                    .clicked()
                                {
                                    confirmed = true;
                                }
                            }
                            // Every game is held: nothing to undo until the
                            // person deals with it and checks again.
                            None => {
                                if ui.button("Check again").clicked() {
                                    check_again = true;
                                }
                            }
                        }
                        if ui.button("Keep it").clicked() {
                            cancelled = true;
                        }
                    });
                });
            if check_again {
                view.request_check(&id);
            }
            if confirmed || cancelled {
                view.confirm_undo = None;
            }
            if confirmed {
                self.history_view = view;
                self.undo_organisation_from_history(&id);
                return;
            }
        }
        self.history_view = view;
        if let Some(id) = select_organisation {
            self.select_organisation_transaction(&id);
        }
        if let Some(route) = go {
            self.go(route);
        }
    }

    /// Undo confirmed on History itself. The Organisation page's own state
    /// opens the transaction from its sealed journal (every refusal it has
    /// applies here unchanged) and its Undo job does the work; History only
    /// starts it and shows the outcome on the row.
    pub(super) fn undo_organisation_from_history(&mut self, id: &str) {
        if self.canonical_organisation_job.is_some() {
            self.history_view.notice = Some(ORGANISATION_UNDO_BUSY.into());
            return;
        }
        self.history_view.notice = None;
        self.select_organisation_transaction(id);
        let opened = self
            .canonical_organisation
            .applied()
            .is_some_and(|held| held.transaction_id == id);
        if !opened || self.canonical_organisation.error().is_some() {
            self.history_view.notice = Some(
                self.canonical_organisation
                    .error()
                    .or(self.canonical_organisation.result_message())
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        "This change could not be opened for Undo. Nothing was changed.".into()
                    }),
            );
            return;
        }
        self.start_canonical_organisation_job(super::CanonicalOrganisationJobKind::Rollback);
        match self.canonical_organisation_job.as_ref() {
            Some(job) => {
                self.history_view
                    .undo_attempts
                    .insert(id.to_owned(), job.id);
            }
            None => {
                self.history_view.notice =
                    Some("Undo could not be started. Nothing was changed.".into());
            }
        }
    }

    /// History's "Open Undo in Rename Games": select exactly this transaction on the
    /// page, from its sealed journal. A running organisation job owns the page
    /// and its copy, so nothing is selected under it.
    pub(super) fn select_organisation_transaction(&mut self, id: &str) {
        let Some(transaction) = self
            .canonical_organisation_history
            .iter()
            .find(|transaction| transaction.transaction_id == id)
            .cloned()
        else {
            return;
        };
        if self.canonical_organisation_job.is_some() {
            self.notice = Some(super::Notice {
                message: "Another organisation job is running, so this transaction was not selected. Open it from History again when the job has finished.".into(),
                done: false,
                technical: format!("Transaction {id}"),
            });
            return;
        }
        self.canonical_organisation
            .select_history_transaction(&transaction);
    }

    /// Recovery stays with the existing native journal controller and its
    /// separate confirmation. History grants no permission to mutate files.
    fn open_recovery_history(&mut self) -> Route {
        self.organisation.view = super::organisation::OrganisationView::RepairHistory;
        Route::Section(Section::Build)
    }

    /// The deep link from a DuckStation History row to the Cheats workflow that
    /// owns its single Undo: lands on that game's Cheats tab.
    pub(super) fn open_duckstation_undo(&mut self, route: Route) -> Route {
        self.mods.select_cheats();
        route
    }

    /// Journals held back because a drive they name did not answer are
    /// looked at again while History is open, at most every half minute.
    pub(super) fn look_again_at_unanswered_journals(&mut self) {
        const AGAIN_AFTER: std::time::Duration = std::time::Duration::from_secs(30);
        let unanswered = self.journal_evidence.iter().any(|item| {
            matches!(
                item.status,
                archivefs_core::dat::rename_apply::seal::EvidenceStatus::Unavailable(_)
            )
        });
        // Never while the last one has not answered; a look that still hangs
        // also keeps its mount set aside (bounded_paths), so none piles up.
        if !self.repair_history_read
            || self.history_asked_again
            || !unanswered
            || self
                .history_looked_again
                .is_some_and(|at| at.elapsed() < AGAIN_AFTER)
        {
            return;
        }
        self.history_looked_again = Some(std::time::Instant::now());
        self.history_asked_again = self.send(0, super::Command::LoadRepairHistory);
    }

    /// Rebuilds the cached model only when the receipts or library changed.
    /// No filesystem access: what followed each rename is read by
    /// [`super::history_follow`], away from the window.
    pub(super) fn refresh_history_model(&mut self) {
        let sources = HistorySources {
            quarantine: &self.repair_history,
            playing_library: &self.playing_library_history,
            organisation: &self.canonical_organisation_history,
            mame: &self.organisation.mame_reconstruction.history,
            evidence: &self.journal_evidence,
        };
        let key = fingerprint(&sources, self.library.games.len())
            .wrapping_add(archivefs_core::dat::rom_organisation::by_name_follow::changes());
        if self.history_view.built_for == Some(key)
            && self
                .history_view
                .built_library
                .as_ref()
                .is_some_and(|snapshot| std::sync::Arc::ptr_eq(&snapshot.0, &self.library))
        {
            return;
        }
        let mut entries = build_entries(&sources, Some(&self.library));
        let journals = self.canonical_organisation.journal_dir();
        let journals = if journals.as_os_str().is_empty() && !cfg!(test) {
            archivefs_core::dat::rename_apply::journal::default_rename_transaction_dir().ok()
        } else {
            (!journals.as_os_str().is_empty()).then(|| journals.to_path_buf())
        };
        if let Some(journals) = journals {
            self.history_follow.list_changed(
                &mut entries,
                &self.canonical_organisation_history,
                &journals,
            );
            #[cfg(test)]
            self.history_follow.finish(&mut entries);
        }
        let previous = std::mem::replace(&mut self.history_view.entries, entries);
        self.history_view.built_library = Some(LibrarySnapshot(self.library.clone()));
        self.history_view.built_for = Some(key);
        let previous: HashMap<_, _> = previous
            .iter()
            .map(|entry| {
                (
                    (entry.source, entry.transaction_id.as_str()),
                    &entry.transaction,
                )
            })
            .collect();
        let valid: HashSet<&str> = self
            .history_view
            .entries
            .iter()
            .filter(|entry| matches!(entry.undo, UndoStatus::Available))
            .filter(|entry| {
                previous
                    .get(&(entry.source, entry.transaction_id.as_str()))
                    .is_some_and(|old| *old == &entry.transaction)
            })
            .map(|entry| entry.transaction_id.as_str())
            .collect();
        self.history_view
            .previews
            .retain(|id, _| valid.contains(id.as_str()));
        if self
            .history_view
            .confirm_undo
            .as_ref()
            .is_some_and(|id| !valid.contains(id.as_str()))
        {
            self.history_view.confirm_undo = None;
        }
    }
}

fn show_filters(ui: &mut egui::Ui, view: &mut HistoryViewState) {
    ui.horizontal_wrapped(|ui| {
        for status in [
            StatusFilter::All,
            StatusFilter::UndoAvailable,
            StatusFilter::Completed,
            StatusFilter::Failed,
        ] {
            if ui
                .selectable_label(view.status == status, status.label())
                .clicked()
            {
                view.status = status;
            }
        }
    });
    let present: Vec<Family> = {
        let mut families: Vec<Family> = view.entries.iter().map(|entry| entry.family).collect();
        families.sort();
        families.dedup();
        families
    };
    if present.len() > 1 && view.kind == Default::default() {
        ui.horizontal_wrapped(|ui| {
            if ui
                .selectable_label(view.family.is_none(), "Every kind")
                .clicked()
            {
                view.family = None;
            }
            for family in present {
                if ui
                    .selectable_label(view.family == Some(family), family.label())
                    .clicked()
                {
                    view.family = Some(family);
                }
            }
        });
    }
    let systems: std::collections::BTreeSet<&String> = view
        .entries
        .iter()
        .flat_map(|entry| &entry.systems)
        .collect();
    ui.horizontal_wrapped(|ui| {
        const DAYS: [(Option<u64>, &str); 4] = [
            (None, "Any time"),
            (Some(1), "Last 24 hours"),
            (Some(7), "Last 7 days"),
            (Some(30), "Last 30 days"),
        ];
        for (days, label) in DAYS {
            ui.selectable_value(&mut view.days, days, label);
        }
        // Kept when its games are gone from the library, so that it can be
        // taken off again.
        if systems.len() > 1 || view.system.is_some() {
            egui::ComboBox::from_id_salt("history-system")
                .selected_text(view.system.as_deref().unwrap_or("Every system"))
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut view.system, None, "Every system");
                    for system in systems {
                        ui.selectable_value(&mut view.system, Some(system.clone()), system);
                    }
                });
        }
    });
    ui.horizontal(|ui| {
        ui.label("Search:");
        let search = ui.add(
            egui::TextEdit::singleline(&mut view.search)
                .hint_text("operation, game, old or new name")
                .id_salt("v2_history_search"),
        );
        crate::gui_v2::shortcuts::register_search(&search);
    });
}

struct HistoryRowRequests<'a> {
    go: &'a mut Option<Route>,
    select_organisation: &'a mut Option<String>,
    preview: &'a mut Option<String>,
    undo: &'a mut Option<String>,
}

/// An earlier Undo attempt that failed is history once a later (resumed) Undo
/// finished the job: the entry reads "Already undone", so the old "Needs
/// attention" must not stay on screen.
fn stale_failed_attempt(job: &super::activity::Job, entry: &HistoryEntry) -> bool {
    job.phase == super::activity::Phase::Failed && matches!(entry.undo, UndoStatus::AlreadyUndone)
}

fn show_row(
    ui: &mut egui::Ui,
    entry: &HistoryEntry,
    view: &HistoryViewState,
    activity: &super::activity::Activity,
    playing_library_busy: bool,
    requests: HistoryRowRequests<'_>,
) {
    ui.push_id(("history-row", &entry.transaction_id), |ui| {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(RichText::new(&entry.summary).strong().size(16.0));
            let when = entry
                .when
                .map(format_time)
                .unwrap_or_else(|| "Time not recorded".into());
            ui.label(format!("{} · {}", entry.outcome.label(), when));
            if let Some(line) = super::history_changes::ran_line(entry.ran) {
                ui.label(line);
            }
            if let Some(line) = super::history_changes::done_line(entry.done) {
                ui.label(line);
            }
            if !entry.systems.is_empty() {
                ui.label(format!("System: {}", entry.systems.join(", ")));
            }
            if let Some(game) = entry.games.first() {
                let extra = entry.games.len().saturating_sub(1);
                ui.label(if extra == 0 {
                    format!("Game: {} · {}", game.title, archivefs_core::platform::display_name_for(&game.platform))
                } else {
                    format!("Game: {} and {extra} more", game.title)
                });
            }
            if let Some(target) = &entry.target {
                ui.label(format!("Where: {target}"));
            }
            if let Some(at) = entry.undone_when {
                let carried = entry
                    .transaction
                    .entries
                    .iter()
                    .filter(|item| {
                        archivefs_core::dat::rom_organisation::game_rename::is_carried_on_undo(item)
                    })
                    .count();
                ui.label(if carried == 0 {
                    format!("Undone {}", format_time(at))
                } else {
                    format!(
                        "Undone {}; {} made since {} brought back with the game",
                        format_time(at),
                        plural(carried, "save", "saves"),
                        if carried == 1 { "was" } else { "were" }
                    )
                });
            }

            // The receipt describes the original operation. A refused Undo can
            // leave it unchanged, so show the attempt separately using Activity's
            // actual outcome and reason rather than inferring success from it.
            if let Some(held) = view.held.get(&entry.transaction_id)
                && matches!(entry.undo, UndoStatus::Available)
            {
                // The last Undo held games back: how many are back, then each
                // held game with why (reviewer C B2), on every Undo route.
                show_held(ui, held);
            } else if (matches!(
                entry.source,
                Source::DuplicateQuarantine | Source::PlayingLibrary | Source::Recompression
            ) || entry.handoff.selects_organisation)
                && let Some(job) = view
                    .undo_attempts
                    .get(&entry.transaction_id)
                    .and_then(|id| activity.jobs.get(id))
                && !stale_failed_attempt(job, entry)
            {
                ui.strong(format!("Latest Undo attempt · {}", job.status_label()));
                ui.label(&job.summary);
                if !job.technical.is_empty() {
                    ui.label(&job.technical);
                }
            }

            // Undo status: current backend truth, with the reason when not.
            let preview = view.previews.get(&entry.transaction_id);
            match (&entry.undo, preview) {
                (UndoStatus::Available, Some(preview)) if !preview.safe() => {
                    ui.strong("Undo unavailable");
                    ui.label(
                        preview
                            .unavailable_because()
                            .unwrap_or_else(|| "The safety check found a problem.".into()),
                    );
                }
                (status @ UndoStatus::Available, _) => {
                    if view.held.contains_key(&entry.transaction_id) {
                        // Reads again what is in the way, then asks to confirm.
                        if ui.button(RichText::new("Try Undo again").strong()).clicked() {
                            *requests.undo = Some(entry.transaction_id.clone());
                        }
                    } else {
                        ui.strong(status.label());
                    }
                    if let Outcome::PartlyUndone { kept, .. } = entry.outcome {
                        ui.label(format!(
                            "{} kept by the last Undo: a game list still used {}, or could not be checked. Undo again checks afresh and removes whatever no list needs. A list that stays damaged keeps its links until it is repaired or removed.",
                            plural(kept, "link was", "links were"),
                            if kept == 1 { "it" } else { "them" },
                        ));
                    }
                }
                (UndoStatus::AlreadyUndone, _) if entry.outcome == Outcome::NothingChanged => {
                    ui.label("Nothing to undo");
                }
                (status @ UndoStatus::AlreadyUndone, _) => {
                    ui.label(status.label());
                }
                (
                    status @ (UndoStatus::Unavailable(reason) | UndoStatus::NeedsReview(reason)),
                    _,
                ) => {
                    ui.strong(status.label());
                    ui.label(reason);
                }
            }
            if let Some(note) = organisation_note(entry) {
                ui.label(note);
            }

            if let Some(failure) = &entry.failure {
                ui.label(&failure.attempted);
                ui.label(&failure.changed);
                ui.label(&failure.cleanup);
                if let Some(reason) = &failure.reason {
                    ui.label(format!("Reason recorded: {reason}"));
                }
            }

            // One primary action per row.
            ui.horizontal_wrapped(|ui| match (&entry.undo, preview) {
                (UndoStatus::Available, None)
                    if view.pending_checks.contains_key(&entry.transaction_id) =>
                {
                    ui.spinner();
                    ui.label("Checking what Undo would do…");
                }
                (UndoStatus::Available, None) => {
                    if ui.button(RichText::new("Preview undo").strong()).clicked() {
                        *requests.preview = Some(entry.transaction_id.clone());
                    }
                }
                // The preview panel below carries the next action.
                (UndoStatus::Available, Some(_)) | (UndoStatus::AlreadyUndone, _) => {}
                _ if entry.source == Source::PbpExport => {
                    ui.label("Use Review recovery records below to inspect the journal.");
                }
                _ => {
                    if ui
                        .button(RichText::new(entry.handoff.label).strong())
                        .clicked()
                    {
                        *requests.go = Some(entry.handoff.route.clone());
                        if entry.handoff.selects_organisation {
                            *requests.select_organisation = Some(entry.transaction_id.clone());
                        }
                    }
                }
            });

            if let Some(preview) = preview {
                let undo_busy = playing_library_busy
                    || view
                        .undo_attempts
                        .values()
                        .any(|id| activity.jobs.get(id).is_some_and(|job| job.active()));
                show_preview(
                    ui,
                    entry,
                    preview,
                    view.save_outlooks.get(&entry.transaction_id),
                    view.pending_checks.contains_key(&entry.transaction_id),
                    undo_busy,
                    requests.go,
                    requests.select_organisation,
                    requests.undo,
                );
            }

            if let Some(line) = &entry.by_name {
                ui.label(line);
            }
            if let Some(record) = &entry.playlists {
                ui.collapsing("Artwork, game lists, playlists and RomM", |ui| {
                    let lines = playlist_lines(record);
                    if let Ok(record) = &**record
                        && record.events.len() > 1
                        && let Some(whole) = playlist_follow::summarise(&record.events, &[])
                    {
                        ui.label(whole);
                    }
                    // Thousands of renamed files are not all drawn: what was
                    // not changed comes first and is always shown.
                    let problem = |line: &&String| {
                        line.starts_with("Left ") || line.starts_with("Not changed ")
                    };
                    let (problems, rest): (Vec<&String>, Vec<&String>) =
                        lines.iter().partition(problem);
                    for line in problems
                        .iter()
                        .chain(rest.iter().take(FOLLOW_LINES_SHOWN))
                    {
                        ui.label(line.as_str());
                    }
                    if rest.len() > FOLLOW_LINES_SHOWN {
                        ui.label(format!(
                            "{} further lines are not shown.",
                            rest.len() - FOLLOW_LINES_SHOWN
                        ));
                    }
                });
            }

            if entry.family == Family::VerificationRename {
                super::history_changes::show(ui, &entry.names, &entry.transaction);
            }

            ui.collapsing("Advanced details", |ui| {
                egui::Grid::new(("history-advanced", &entry.transaction_id))
                    .num_columns(2)
                    .striped(true)
                    .show(ui, |ui| {
                        for (label, value) in &entry.advanced {
                            ui.label(label);
                            ui.monospace(value);
                            ui.end_row();
                        }
                    });
            });
        });
    });
}

/// What History shows of the RetroArch playlist changes recorded for one
/// entry: each change (with the rename, or with its Undo), the entries
/// re-pointed, the playlists rewritten with the backup kept for each, and
/// the playlists not changed with why. Read-only.
pub(super) fn playlist_lines(record: &Result<PlaylistRecord, String>) -> Vec<String> {
    // Never the person's own RomM records in tests.
    let romm = if cfg!(test) {
        None
    } else {
        current_romm_cache()
    };
    playlist_lines_with(record, romm.as_deref())
}

/// EmuWiz's last import of RomM's records, read again only when the file
/// changed (History is drawn every frame).
fn current_romm_cache()
-> Option<std::sync::Arc<archivefs_core::identity_source::cache::IdentityCache>> {
    use archivefs_core::identity_source::cache::IdentityCacheLocation;
    use archivefs_core::identity_source::model::IdentityProvider;
    use std::sync::{Arc, Mutex};
    type Held = Option<(
        Option<std::time::SystemTime>,
        Option<Arc<archivefs_core::identity_source::cache::IdentityCache>>,
    )>;
    static HELD: Mutex<Held> = Mutex::new(None);
    let root = archivefs_core::identity_source::settings::default_identity_root().ok()?;
    let path = IdentityCacheLocation::new(&root, IdentityProvider::Romm).cache_path();
    let stamp = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
    let mut held = HELD.lock().ok()?;
    if let Some((seen, cache)) = held.as_ref()
        && *seen == stamp
    {
        return cache.clone();
    }
    let cache = archivefs_core::dat::rom_organisation::playlist_follow::romm_cache().map(Arc::new);
    *held = Some((stamp, cache.clone()));
    cache
}

/// [`playlist_lines`] with RomM's records from the last import, to confirm
/// what RomM did with each predicted entry.
pub(super) fn playlist_lines_with(
    record: &Result<PlaylistRecord, String>,
    romm: Option<&archivefs_core::identity_source::cache::IdentityCache>,
) -> Vec<String> {
    let record = match record {
        Ok(record) => record,
        Err(why) => return vec![format!("The playlist record could not be read: {why}")],
    };
    let mut lines = Vec::new();
    for event in &record.events {
        let when = format_time(event.at_unix);
        let with = match event.kind {
            FollowKind::Follow => "With the change",
            FollowKind::Undo => "With its Undo",
        };
        if matches!(event.target, Target::EsDeMedia | Target::RomMedia) {
            artwork_lines(event, with, &when, &mut lines);
            continue;
        }
        if event.target == Target::Romm {
            romm_lines(event, with, &when, romm, &mut lines);
            continue;
        }
        let (app, list) = match event.target {
            Target::RetroArch => ("RetroArch was open", "playlist"),
            Target::RomGamelist => ("ES-DE may have been open", "game list"),
            _ => ("ES-DE may have been open", "ES-DE gamelist"),
        };
        if event.retroarch_running {
            lines.push(format!("{with} ({when}): {app}, so no {list} was changed."));
            continue;
        }
        lines.push(format!(
            "{with} ({when}): {} {list} entr{} re-pointed in {} {list}{}.",
            event.items,
            if event.items == 1 { "y" } else { "ies" },
            event.rewritten.len(),
            if event.rewritten.len() == 1 { "" } else { "s" },
        ));
        for (playlist, backup) in &event.rewritten {
            lines.push(if backup.as_os_str().is_empty() {
                format!("Created {}", playlist.display())
            } else {
                format!(
                    "Changed {} (backup kept: {})",
                    playlist.display(),
                    backup.display()
                )
            });
        }
        for (playlist, why) in &event.skipped {
            lines.push(format!("Not changed {}: {why}", playlist.display()));
        }
    }
    let backups: usize = record
        .events
        .iter()
        .filter(|e| {
            !matches!(
                e.target,
                Target::EsDeMedia | Target::RomMedia | Target::Romm
            )
        })
        .flat_map(|e| &e.rewritten)
        .filter(|(_, backup)| !backup.as_os_str().is_empty())
        .count();
    if backups > 0 {
        lines.push(format!(
            "{backups} backup{} kept beside the files (EmuWiz never removes them).",
            if backups == 1 { "" } else { "s" }
        ));
        if record
            .events
            .iter()
            .any(|e| matches!(e.target, Target::RomGamelist))
        {
            lines.push(
                "Exception: a gamelist.xml or metadata.pegasus.txt copy is removed once an Undo has restored that file exactly; it is kept whenever the file differs in any way."
                    .into(),
            );
        }
    }
    lines
}

/// History lines for one RomM event: nothing was sent to RomM; each moved
/// game's predicted outcome, confirmed (or not yet) by the last import of
/// RomM's records. Predictions and confirmed results are always labelled.
fn romm_lines(
    event: &PlaylistEvent,
    with: &str,
    when: &str,
    romm: Option<&archivefs_core::identity_source::cache::IdentityCache>,
    lines: &mut Vec<String>,
) {
    use archivefs_core::identity_source::romm::continuity;
    lines.push(format!(
        "{with} ({when}): nothing was sent to RomM. What RomM does at its next scan was predicted; an import of RomM's records after that scan confirms it."
    ));
    let changed_at = i64::try_from(event.at_unix).unwrap_or(i64::MAX);
    for prediction in &event.romm {
        lines.push(match romm {
            Some(cache) => continuity::confirmation_line(
                prediction,
                &continuity::confirm(cache, prediction, changed_at),
            ),
            None => format!(
                "{} (not confirmed: there are no imported RomM records)",
                continuity::prediction_line(prediction)
            ),
        });
    }
}

/// History lines for one ES-DE artwork event: the renames planned (recorded
/// before any was made), or made, and the files left with their name.
fn artwork_lines(event: &PlaylistEvent, with: &str, when: &str, lines: &mut Vec<String>) {
    let art = if event.target == Target::RomMedia {
        "artwork or manual"
    } else {
        "ES-DE artwork"
    };
    if event.planned {
        lines.push(format!(
            "{with} ({when}): {} {art} rename{} planned (recorded before any was made).",
            event.rewritten.len(),
            if event.rewritten.len() == 1 { "" } else { "s" },
        ));
        return;
    }
    if event.retroarch_running {
        lines.push(format!(
            "{with} ({when}): ES-DE may have been open, so no artwork was renamed."
        ));
        return;
    }
    lines.push(format!(
        "{with} ({when}): {} {art} file{} renamed.",
        event.items,
        if event.items == 1 { "" } else { "s" },
    ));
    for (from, to) in &event.rewritten {
        lines.push(format!("Renamed {} to {}", from.display(), to.display()));
    }
    for (file, why) in &event.skipped {
        lines.push(format!("Left {}: {why}", file.display()));
    }
}

/// What History says, beyond the status label, about a ROM Organisation
/// rename/move row. A finished Undo is shown as completed; an unmarked plain
/// rename is explained instead of silently offering nothing, because EmuWiz can
/// only open a transaction for Organisation Undo when the catalogue marker it
/// sealed before moving anything proves where it came from.
fn organisation_note(entry: &HistoryEntry) -> Option<&'static str> {
    if entry.source != Source::CanonicalOrganisation || entry.outcome == Outcome::NothingChanged {
        return None;
    }
    if entry.handoff.selects_organisation {
        return matches!(entry.undo, UndoStatus::AlreadyUndone).then_some(
            "This organisation was already undone and nothing is left to reverse, so no Roll back is offered.",
        );
    }
    let plain_rename = !entry.transaction.entries.is_empty()
        && entry
            .transaction
            .entries
            .iter()
            .all(|item| matches!(item.operation, TransactionOperation::RenameMove));
    (plain_rename && !matches!(entry.undo, UndoStatus::AlreadyUndone)).then_some(
        "This record carries no sealed Organisation marker. If ROM Organisation made it before EmuWiz sealed that marker, historical Undo from the Organisation page cannot be safely verified and is not offered; use the workflow that made it.",
    )
}

use archivefs_core::dat::rom_organisation::game_rename::{
    HeldGame, UndoSaveOutlook, is_save_in_the_way,
};

/// How many game names the preview lists before "and N more".
const NAMED_GAMES: usize = 5;

/// The preview's plain lines for an Undo of a rename or move: each game that
/// gets its old name back (with the newer saves that come along), then each
/// game left as it is, with why. Held games are never in the first part.
pub(super) fn undo_outlook_lines(found: &UndoSaveOutlook, will_change: &[String]) -> Vec<String> {
    let mut lines = Vec::new();
    if found.in_flight > 0 {
        lines.push(format!(
            "EmuWiz was interrupted while it moved {}. Undo finishes that first.",
            plural(found.in_flight, "file", "files")
        ));
    }
    for (game, saves) in found.games.iter().take(NAMED_GAMES) {
        lines.push(match saves {
            0 => format!("{game} gets its old name back."),
            1 => format!("{game} gets its old name back, and 1 newer save comes with it."),
            n => format!("{game} gets its old name back, and {n} newer saves come with it."),
        });
    }
    if found.games.len() > NAMED_GAMES {
        lines.push(format!(
            "And {} more games get their old names back.",
            found.games.len() - NAMED_GAMES
        ));
    }
    if found.games.is_empty() && found.held.is_empty() {
        lines.extend(will_change.iter().map(|line| format!("Undo would: {line}")));
    }
    lines.extend(found.held.iter().map(|held| held.reason.clone()));
    lines.extend(found.notice.map(str::to_string));
    lines
}

/// The confirm box's button: "Undo now", "Undo 4 of 5 games" when some are
/// held back, or `None` when every game is (then only Check again). "Finish
/// Undo" while a file is still in flight: that is settled whatever is held.
pub(super) fn confirm_button(outlook: Option<&Result<UndoSaveOutlook, String>>) -> Option<String> {
    match outlook {
        Some(Ok(found)) if found.in_flight > 0 => Some("Finish Undo".to_string()),
        Some(Ok(found)) if !found.held.is_empty() => {
            let total = found.games.len() + found.held.len();
            (!found.games.is_empty())
                .then(|| format!("Undo {} of {total} games", found.games.len()))
        }
        Some(Err(_)) => None,
        _ => Some(ORGANISATION_UNDO_CONFIRM.to_string()),
    }
}

/// The games an Undo left as they are: how many are back, then each held
/// game with why, Open folder for a save in its way, and its path under
/// Details.
fn show_held(ui: &mut egui::Ui, held: &HeldAfterUndo) {
    if held.back == 0 {
        match held.games.as_slice() {
            [one] if is_save_in_the_way(&one.reason) => {
                let (head, rest) = one.reason.split_once(". ").unwrap_or((&one.reason, ""));
                ui.strong(format!("{head}."));
                ui.label(rest);
                if let Some(older) = &one.in_the_way {
                    open_folder_of(ui, older);
                    ui.collapsing("Details", |ui| {
                        ui.label(format!("In the way: {}", older.display()));
                    });
                }
                return;
            }
            _ => {
                ui.strong(format!(
                    "Not undone yet: {} stay as they are.",
                    plural(held.games.len(), "game", "games")
                ));
            }
        }
    } else {
        ui.strong(format!(
            "Partly undone: {} of {} games {} back.",
            held.back,
            held.total,
            if held.back == 1 { "is" } else { "are" }
        ));
    }
    for game in &held.games {
        ui.label(&game.reason);
        if let Some(older) = &game.in_the_way {
            open_folder_of(ui, older);
        }
    }
    ui.collapsing("Details", |ui| {
        for game in &held.games {
            ui.label(format!("Held: {}", game.game.display()));
            if let Some(older) = &game.in_the_way {
                ui.label(format!("In the way: {}", older.display()));
            }
        }
    });
}

/// An "Open folder" button for the folder holding `file`.
fn open_folder_of(ui: &mut egui::Ui, file: &std::path::Path) {
    if let Some(folder) = file.parent()
        && ui
            .button("Open folder")
            .on_hover_text(folder.display().to_string())
            .clicked()
    {
        let _ = crate::open_folder_in_file_manager(folder);
    }
}

#[allow(clippy::too_many_arguments)] // each is one of the preview's own outputs
fn show_preview(
    ui: &mut egui::Ui,
    entry: &HistoryEntry,
    preview: &UndoPreview,
    outlook: Option<&Result<UndoSaveOutlook, String>>,
    checking: bool,
    undo_busy: bool,
    go: &mut Option<Route>,
    select_organisation: &mut Option<String>,
    undo_request: &mut Option<String>,
) {
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.strong("Undo preview - nothing has been changed");
        if let Some(target) = &preview.target {
            ui.label(format!("Affected: {target}"));
        }
        match outlook {
            // What really happens to each game and its saves made since,
            // read off the window thread (owner 2026-12-22).
            Some(Ok(found)) if !checking => {
                for line in undo_outlook_lines(found, &preview.will_change) {
                    ui.label(line);
                }
                for held in &found.held {
                    if let Some(older) = &held.in_the_way {
                        open_folder_of(ui, older);
                    }
                }
            }
            Some(Err(refused)) if !checking => {
                ui.label(format!("Undo would not run now: {refused}"));
            }
            _ if checking => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Checking again what Undo would do…");
                });
            }
            _ => {
                for line in &preview.will_change {
                    if entry.source == Source::PbpExport {
                        ui.label(format!("Recovery note: {line}"));
                    } else {
                        ui.label(format!("Undo would: {line}"));
                    }
                }
            }
        }
        ui.collapsing("Details", |ui| {
            ui.label(format!("Original operation: {}", preview.operation));
            ui.label(format!("Uses: {}", preview.receipt));
            if let Some(Ok(found)) = outlook {
                for older in found.held.iter().filter_map(|held| held.in_the_way.as_ref()) {
                    ui.label(format!("In the way: {}", older.display()));
                }
            }
        });
        if preview.safe() && entry.source == Source::PbpExport {
            ui.label(format!("Recorded evidence: {} looked unchanged. This page does not offer PBP Undo.", plural(preview.checked, "item", "items")));
        } else if preview.safe() {
            ui.label(format!(
                "Safety check: {} looked unchanged. EmuWiz re-verifies everything again when you undo.",
                plural(preview.checked, "item", "items")
            ));
        } else {
            for blocker in &preview.blockers {
                ui.label(format!("Blocked: {}", blocker.describe()));
            }
        }
        if entry.source == Source::PbpExport {
            ui.label("This read-only check covers recorded metadata and presence. Review the journal and retained recovery stage before any separate recovery action.");
        } else if entry.handoff.selects_organisation {
            ui.label("This preview checks recorded details only. Undo checks every file again before it moves anything back.");
        } else {
            ui.label("This preview checks recorded metadata, link targets or presence only. The owning workflow repeats its full verification before undo changes any files.");
        }
        for warning in &preview.warnings {
            ui.label(format!("Note: {warning}"));
        }
        if preview.safe() && matches!(entry.undo, UndoStatus::Available) {
            match entry.source {
                Source::DuplicateQuarantine
                | Source::PlayingLibrary
                | Source::CanonicalOrganisation
                | Source::MameReconstruction
                | Source::MameInternalRepair
                | Source::Recompression
                    if matches!(
                        entry.source,
                        Source::DuplicateQuarantine | Source::Recompression
                    )
                        || entry.handoff.selects_organisation
                        || (entry.family == Family::Mame
                            && super::mame_reconstruction::undo_actionable(&entry.transaction))
                        || (entry.source == Source::PlayingLibrary
                            && (undoes_here_as_plain_links(&entry.transaction)
                                || entry.retrodeck_phase
                                    == Some(archivefs_core::launch::es_de_publish::operation::Phase::Completed))) => {
                    if crate::ui::components::action_button(
                        ui,
                        RichText::new("Undo").strong(),
                        crate::ui::components::ActionStyle::Undo,
                        !undo_busy,
                    )
                    .on_disabled_hover_text("Another Undo is still running.")
                    .clicked()
                    {
                        *undo_request = Some(entry.transaction_id.clone());
                    }
                }
                _ => {
                    ui.label("Undo for this kind of operation is run from the workflow that owns it.");
                    if ui.button(RichText::new(entry.handoff.label).strong()).clicked() {
                        *go = Some(entry.handoff.route.clone());
                        if entry.handoff.selects_organisation {
                            *select_organisation = Some(entry.transaction_id.clone());
                        }
                    }
                }
            }
        } else if ui.button(entry.handoff.label).clicked() {
            *go = Some(entry.handoff.route.clone());
            if entry.handoff.selects_organisation {
                *select_organisation = Some(entry.transaction_id.clone());
            }
        }
    });
}

#[cfg(test)]
pub(super) mod tests;

#[cfg(test)]
mod other_sections_tests {
    use super::*;

    #[test]
    fn the_empty_card_waits_for_and_yields_to_the_other_sections() {
        assert_eq!(other_sections(true, false, false), OtherSections::None);
        assert_eq!(
            other_sections(true, true, false),
            OtherSections::HaveEntries
        );
        assert_eq!(
            other_sections(true, false, true),
            OtherSections::HaveEntries
        );
        assert_eq!(
            other_sections(false, false, false),
            OtherSections::NotKnownYet
        );
        assert_eq!(
            other_sections(false, false, true),
            OtherSections::HaveEntries
        );
    }
}
