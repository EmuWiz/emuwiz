//! Duplicate-quarantine Undo presentation. The core remains the sole rollback engine.
use archivefs_core::repair::quarantine_removal::removed_for_good;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use archivefs_core::dat::rename_apply::{
    RollbackOutcome, journal,
    model::{EntryState, RenameTransaction, RollbackResult, TransactionEntry, TransactionState},
};
use archivefs_core::repair::{QuarantineRollbackOutcome, rollback_quarantine_entries};

use super::{App, activity, backend::DuplicateRepairRecord};

pub(super) struct DuplicateUndoResult {
    pub generation: u64,
    pub record: DuplicateRepairRecord,
    pub outcome: Result<QuarantineRollbackOutcome, String>,
}

/// Whether the file is in quarantine, as far as its receipt says.
pub(super) fn needs_restore(entry: &TransactionEntry) -> bool {
    removed_for_good(entry).is_none()
        && matches!(
            entry.state,
            EntryState::Applied | EntryState::RollbackFailed | EntryState::RollingBack
        )
}

#[cfg(test)]
pub(super) fn undo(
    record: DuplicateRepairRecord,
    cancel: &AtomicBool,
    generation: u64,
) -> DuplicateUndoResult {
    undo_only(record, None, cancel, generation)
}

/// Puts back the files of `record` lying at `only`, or all of them.
pub(super) fn undo_only(
    mut record: DuplicateRepairRecord,
    only: Option<BTreeSet<PathBuf>>,
    cancel: &AtomicBool,
    generation: u64,
) -> DuplicateUndoResult {
    // A failed move is not eligible for another rollback pass in the shared engine.
    // Re-enter its existing recovery reconciliation instead of blindly skipping it
    // (which could otherwise claim full success). Reconciliation proves whether the
    // recorded object is still quarantined, already restored, or needs manual review.
    // Undo starts from the durable journal, never from a display snapshot;
    // the engine verifies it against its independent seal before trusting it.
    let held = record.transaction.clone();
    if let Some(path) =
        journal::journal_path(&record.journal_dir, &record.transaction.transaction_id)
        && let Ok(persisted) = journal::read_journal(&path)
        && persisted.transaction_id == record.transaction.transaction_id
    {
        record.transaction = persisted;
    }
    // The re-entry is recorded only after the journal is proven unchanged.
    let outcome = archivefs_core::dat::rename_apply::reenter_recovery_reconciliation(
        &mut record.transaction,
        &record.journal_dir,
    )
    .and_then(|()| {
        rollback_quarantine_entries(
            &mut record.transaction,
            &record.journal_dir,
            cancel,
            &record.trusted_root,
            only.as_ref(),
        )
    });
    // A changed journal is never adopted as this record, nor overwritten.
    if let Err(error) = &outcome
        && archivefs_core::dat::rename_apply::is_journal_integrity_loss(error)
    {
        record.transaction = held;
        return DuplicateUndoResult {
            generation,
            record,
            outcome,
        };
    }
    // An I/O error can follow progress, including an unpersisted terminal state.
    // Prefer the durable receipt; never claim completion from that failed write.
    if outcome.is_err() {
        if let Some(path) =
            journal::journal_path(&record.journal_dir, &record.transaction.transaction_id)
            && let Ok(persisted) = journal::read_journal(&path)
        {
            record.transaction = persisted;
        } else {
            record.transaction.state = TransactionState::RollbackFailed;
        }
    }
    DuplicateUndoResult {
        generation,
        record,
        outcome,
    }
}

pub(super) struct DuplicateUndoJob {
    pub id: u64,
    pub generation: u64,
    pub before: DuplicateRepairRecord,
    /// The files asked for, when it was not the whole receipt.
    pub only: Option<BTreeSet<PathBuf>>,
}

fn same_receipt(a: &DuplicateRepairRecord, b: &DuplicateRepairRecord) -> bool {
    a.transaction == b.transaction
        && a.trusted_root == b.trusted_root
        && a.journal_dir == b.journal_dir
}

/// The files this Undo put back keep what the library verified about them,
/// where their contents are still the same.
pub(super) fn keep_saved_checks(
    before: &TransactionSnapshot,
    after: &RenameTransaction,
    cancel: &AtomicBool,
) {
    let back: Vec<&TransactionEntry> = after
        .entries
        .iter()
        .filter(|entry| entry.state == EntryState::RolledBack)
        .filter(|entry| before.contains(&entry.destination_path))
        .collect();
    if back.is_empty() {
        return;
    }
    // Without it the games are only checked again, so it never fails an Undo.
    if let Ok(database) = archivefs_core::default_database_path() {
        let _ = archivefs_core::reattest_put_back(&database, &back, cancel);
    }
}

/// Said before copies are moved.
pub(super) const HANDOVER_SAID: &str = "Favourites, collections, game details and play history of a moved copy are shown with the copy that stays, and go back with Undo.";

/// Notes, before the first file moves, that the favourites, collections and
/// details of these copies pass to the copies that stay.
pub(super) fn note_handover(journal_dir: &std::path::Path, transaction: &RenameTransaction) {
    // Tests never reach the person's own library.
    if cfg!(test) {
        return;
    }
    let noted = archivefs_core::default_database_path()
        .map_err(|error| error.to_string())
        .and_then(|library| {
            archivefs_core::repair::quarantine_handover::note_before_moving(
                &library,
                journal_dir,
                transaction,
            )
        });
    if let Err(why) = noted {
        log::warn!("favourites of the quarantined copies stay with them: {why}");
    }
}

/// Library record of each copy in quarantine, to the record it is shown as.
pub(super) fn shown_with_the_copy_that_stayed(
    library: Option<&Path>,
) -> std::collections::HashMap<i64, i64> {
    use archivefs_core::dat::rename_apply::journal::default_rename_transaction_dir;
    match (library, default_rename_transaction_dir()) {
        (Some(library), Ok(journals)) => {
            archivefs_core::repair::quarantine_handover::stands_for(&journals, library)
        }
        _ => Default::default(),
    }
}

/// Brings favourites, collections and details in line with a quarantine
/// receipt, after a move or an Undo. Never fails either: what is cut short is
/// finished at the next start.
pub(super) fn settle_handover(journal_dir: &std::path::Path, transaction: &RenameTransaction) {
    match archivefs_core::repair::quarantine_handover::settle(journal_dir, transaction) {
        Ok(0) => {}
        Ok(_) => HANDED_OVER.store(true, Ordering::Release),
        Err(why) => {
            log::warn!("favourites and collections are brought in line at the next start: {why}");
        }
    }
}

/// Favourites, collections or play history are shown with another copy than
/// the window read: it reads them again.
static HANDED_OVER: AtomicBool = AtomicBool::new(false);

pub(super) fn take_handed_over() -> bool {
    HANDED_OVER.swap(false, Ordering::AcqRel)
}

/// Finishes at the start what was cut short. `false`: not now, because the
/// person can still undo a repair of the library and nothing may be saved to
/// it by itself until then.
pub(super) fn finish_handovers(journal_dir: &Path) -> bool {
    let held = archivefs_core::default_database_path()
        .is_ok_and(|library| super::library_repair::holds_automatic_changes_to(&library));
    if held {
        return false;
    }
    if archivefs_core::repair::quarantine_handover::catch_up(journal_dir) > 0 {
        HANDED_OVER.store(true, Ordering::Release);
    }
    true
}

/// Where the files of a receipt that are still in quarantine lie.
pub(super) type TransactionSnapshot = BTreeSet<PathBuf>;

pub(super) fn still_aside(transaction: &RenameTransaction) -> TransactionSnapshot {
    transaction
        .entries
        .iter()
        .filter(|entry| needs_restore(entry))
        .map(|entry| entry.destination_path.clone())
        .collect()
}

/// Undo of a quarantine receipt chosen in Repair History or DATs; `None` for
/// any other receipt.
pub(crate) fn undo_quarantine_journal(
    transaction: &mut RenameTransaction,
    journal_dir: &Path,
    cancel: &AtomicBool,
) -> Option<Result<RollbackOutcome, String>> {
    use super::history_view::{Source, source_of};
    if source_of(transaction) != Source::DuplicateQuarantine {
        return None;
    }
    let root = PathBuf::from(&transaction.source_scan_root);
    let before = still_aside(transaction);
    let outcome = rollback_quarantine_entries(transaction, journal_dir, cancel, &root, None);
    keep_saved_checks(&before, transaction, cancel);
    settle_handover(journal_dir, transaction);
    Some(outcome.map(|done| done.rollback))
}

impl App {
    pub(super) fn undo_history_entry(&mut self, transaction_id: &str) {
        self.undo_receipt(transaction_id, None);
    }

    /// Undo of one receipt, or of its files lying at `only`.
    pub(super) fn undo_receipt(&mut self, transaction_id: &str, only: Option<BTreeSet<PathBuf>>) {
        // Every refusal is said out loud: a confirmed Undo that silently did
        // nothing read as "done" (Night Watch II B-06).
        if self.undo_job.is_some() {
            self.history_view.notice = Some(
                "Another Undo is still running. Nothing was started; try again when it has finished."
                    .into(),
            );
            return;
        }
        let mut records = self
            .repair_history
            .iter()
            .filter(|record| record.transaction.transaction_id == transaction_id);
        let Some(record) = records.next().cloned() else {
            self.history_view.notice = Some(
                "This receipt is no longer loaded, so nothing was undone. Reload History and try again."
                    .into(),
            );
            return;
        };
        if records.next().is_some() {
            self.history_view.notice = Some(
                "Two loaded receipts share this id, so EmuWiz cannot tell which to undo. Nothing was changed."
                    .into(),
            );
            return;
        }
        self.history_view.notice = None;
        self.undo_generation = self.undo_generation.wrapping_add(1);
        let generation = self.undo_generation;
        let id = self.activity.queue(
            "Undoing the duplicate quarantine",
            super::routes::Route::Section(super::routes::Section::History),
            false,
        );
        // Activity bounds its retained jobs; don't retain links to evicted jobs.
        self.history_view
            .undo_attempts
            .retain(|_, id| self.activity.jobs.contains_key(id));
        self.history_view
            .undo_attempts
            .insert(transaction_id.to_owned(), id);
        self.undo_job = Some(DuplicateUndoJob {
            id,
            generation,
            before: record.clone(),
            only: only.clone(),
        });
        self.undo_confirm = None;
        if !self.send(
            id,
            super::backend::Command::UndoDuplicateRepair {
                generation,
                record: Box::new(record),
                only,
                cancel: std::sync::Arc::new(AtomicBool::new(false)),
            },
        ) {
            self.undo_job = None;
        }
    }

    pub(super) fn duplicate_undo_done(&mut self, id: u64, mut result: DuplicateUndoResult) {
        // Files came back, or their state is uncertain: check again,
        // whichever Undo this answer belongs to.
        self.forget_duplicate_results();
        let Some(job) = self.undo_job.as_ref() else {
            self.activity.supersede(
                id,
                "Obsolete Undo completion ignored; History was preserved.".into(),
            );
            return;
        };
        if job.id != id {
            self.activity.supersede(
                id,
                "Obsolete Undo completion ignored; the newer job remains active.".into(),
            );
            return;
        }
        if job.generation != result.generation
            || self.undo_generation != result.generation
            || job.before.transaction.transaction_id != result.record.transaction.transaction_id
            || job.before.trusted_root != result.record.trusted_root
            || job.before.journal_dir != result.record.journal_dir
            || !self.activity.jobs.get(&id).is_some_and(|row| row.active())
        {
            return;
        }
        let matching = self
            .repair_history
            .iter()
            .filter(|record| {
                record.transaction.transaction_id == job.before.transaction.transaction_id
            })
            .collect::<Vec<_>>();
        if matching.len() != 1 || !same_receipt(matching[0], &job.before) {
            self.undo_job = None;
            self.activity.supersede(
                id,
                "Undo completion requires review: newer recovery evidence was preserved.".into(),
            );
            return;
        }
        let only = self.undo_job.take().and_then(|job| job.only);
        // The refusal that pointed at this Undo no longer applies.
        self.history_view.notice = None;
        if result.outcome.is_err() && result.record.transaction.is_fully_rolled_back() {
            // Readback cannot acknowledge a failed write/sync. This is only the
            // displayed recovery snapshot: retain the actual journal unchanged
            // for explicit review/reload rather than painting it as successful.
            result.record.transaction.state = TransactionState::RollbackFailed;
        }
        let (summary, settled) = match &result.outcome {
            Ok(outcome) => match &outcome.rollback.result {
                RollbackResult::FullyRolledBack if result.record.transaction.is_fully_rolled_back() => (
                    "The quarantined file was restored safely.".to_string(), activity::Settled::Done,
                ),
                // Files left in quarantine on purpose, or removed for good.
                RollbackResult::FullyRolledBack if result.record.transaction.entries.iter().all(|entry| {
                    entry.state == EntryState::RolledBack
                        || removed_for_good(entry).is_some()
                        || only.as_ref().is_some_and(|only| !only.contains(&entry.destination_path))
                }) => (
                    "The chosen files are back where they were.".to_string(), activity::Settled::Done,
                ),
                RollbackResult::FullyRolledBack => (
                    "Undo could not confirm restoration; the recovery receipt is inconsistent. Review History.".into(),
                    activity::Settled::Failed("Rollback outcome and transaction receipt disagree; retained for review.".into()),
                ),
                rollback => {
                    let failed = rollback.failed();
                    let stopped = failed.iter().any(|(_, reason)| reason == "rollback cancelled while entries were still applied");
                    let restored = result.record.transaction.entries.iter()
                        .filter(|entry| entry.state == EntryState::RolledBack).count();
                    let summary = if stopped {
                        format!("Undo was stopped before restoration completed. {restored} file(s) restored. Review History to retry the remaining files.")
                    } else if matches!(rollback, RollbackResult::PartiallyRolledBack { .. }) {
                        format!("Undo only partially restored the quarantined files. {restored} file(s) restored. Review History to resolve the remaining problems and retry.")
                    } else if result.record.transaction.entries.iter().any(|entry|
                        matches!(entry.state, EntryState::Applying | EntryState::RollingBack)) {
                        "Undo remains uncertain; restoration could not be confirmed. Review History and the recovery journal.".to_string()
                    } else {
                        "Undo failed to restore the remaining quarantined files. Review History to resolve the problems and retry.".to_string()
                    };
                    let detail = failed.iter().map(|(path, reason)| format!("{}: {reason}", path.display()))
                        .chain(std::iter::once(format!("Recovery journal: {}", result.record.journal_dir.display())))
                        .collect::<Vec<_>>().join("\n");
                    let settled = if stopped { activity::Settled::Stopped } else { activity::Settled::Failed(detail) };
                    (summary, settled)
                }
            },
            Err(error) => (
                "Undo could not confirm restoration. Review History and the recovery journal before retrying.".to_string(),
                activity::Settled::Failed(format!("{error}\nRecovery journal: {}", result.record.journal_dir.display())),
            ),
        };
        let transaction_id = result.record.transaction.transaction_id.clone();
        if let Some(existing) = self.repair_history.iter_mut().find(|item| {
            item.transaction.transaction_id == result.record.transaction.transaction_id
        }) {
            *existing = result.record;
        }
        // A retry must preview the new receipt, never reuse an earlier safety check.
        self.history_view.built_for = None;
        self.history_view.previews.remove(&transaction_id);
        if self.history_view.confirm_undo.as_ref() == Some(&transaction_id) {
            self.history_view.confirm_undo = None;
        }
        self.repair_result = Some(summary.clone());
        self.activity.settle(id, summary, settled);
    }
}
