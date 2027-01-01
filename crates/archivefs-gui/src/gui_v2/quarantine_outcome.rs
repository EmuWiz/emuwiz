//! What a duplicate-quarantine Apply actually did, read from the recorded
//! transaction instead of from the fact that the worker returned at all.
//!
//! The core executor (`repair::quarantine::apply_quarantine_transaction`)
//! returns `Ok` with the transaction in `ApplyFailed` when it stopped part
//! way: a cancel observed between entries, or one entry whose re-proof,
//! preflight or move failed. Earlier entries may already be in quarantine.
//! Blue used to word every `Ok` as "moved to quarantine" and settle Activity
//! as Finished (Night Watch S04-03 / S06-05); this module makes the shown
//! outcome agree with the receipt, and History's own wording.
use super::activity::Settled;
use super::backend::DuplicateRepairRecord;
use archivefs_core::dat::rename_apply::model::{EntryState, RenameTransaction, TransactionState};
use archivefs_core::repair::MultiFileProtection;
use std::collections::HashSet;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum QuarantineOutcome {
    /// Every entry was moved.
    Moved { count: usize },
    /// Some entries were moved before the batch stopped; the rest stayed.
    StoppedPartway {
        applied: usize,
        total: usize,
        reason: Option<String>,
        cancelled: bool,
    },
    /// Nothing was moved.
    NothingMoved {
        reason: Option<String>,
        cancelled: bool,
    },
}

pub(super) fn classify(transaction: &RenameTransaction, cancelled: bool) -> QuarantineOutcome {
    let applied = transaction.applied_count();
    let total = transaction.entries.len();
    let reason = transaction
        .entries
        .iter()
        .find(|entry| entry.state != EntryState::Applied)
        .and_then(|entry| entry.failure_reason.clone());
    match transaction.state {
        TransactionState::Applied | TransactionState::Finalised if applied == total => {
            QuarantineOutcome::Moved { count: applied }
        }
        _ if applied == 0 => QuarantineOutcome::NothingMoved { reason, cancelled },
        _ => QuarantineOutcome::StoppedPartway {
            applied,
            total,
            reason,
            cancelled,
        },
    }
}

impl QuarantineOutcome {
    pub(super) fn is_complete(&self) -> bool {
        matches!(self, QuarantineOutcome::Moved { .. })
    }

    /// The sentence shown on the page that started the Apply.
    pub(super) fn message(&self) -> String {
        match self {
            QuarantineOutcome::Moved { count } => format!(
                "Moved {count} file(s) to EmuWiz quarantine. Nothing was deleted, and this change can be undone from History."
            ),
            QuarantineOutcome::StoppedPartway {
                applied,
                total,
                reason,
                cancelled,
            } => {
                let why = why(reason.as_deref(), *cancelled);
                // History lists a partial quarantine receipt as "needs review";
                // it does not offer a one-click Undo for it, so do not promise one.
                format!(
                    "Stopped part way: moved {applied} of {total} file(s) to EmuWiz quarantine, then stopped because {why}. Nothing was deleted. The moved files stay in quarantine; History lists this receipt as needing review until it is checked. The other files were not touched."
                )
            }
            QuarantineOutcome::NothingMoved { reason, cancelled } => {
                let why = why(reason.as_deref(), *cancelled);
                format!("Nothing was moved: {why}. Check the duplicates again before retrying.")
            }
        }
    }

    /// A stop is only "Stopped" when the receipt records no failure of its
    /// own; a late Stop press never hides a real re-proof or rename failure.
    fn only_stopped(&self) -> bool {
        match self {
            QuarantineOutcome::Moved { .. } => false,
            QuarantineOutcome::StoppedPartway {
                reason, cancelled, ..
            }
            | QuarantineOutcome::NothingMoved { reason, cancelled } => {
                *cancelled && reason.is_none()
            }
        }
    }

    /// How Activity should settle the job that produced this receipt.
    pub(super) fn settled(&self) -> Settled {
        match self {
            QuarantineOutcome::Moved { .. } => Settled::Done,
            other if other.only_stopped() => Settled::Stopped,
            other => Settled::Failed(other.message()),
        }
    }
}

/// The recorded reason first; the Stop press is added, never substituted.
fn why(reason: Option<&str>, cancelled: bool) -> String {
    match (reason, cancelled) {
        (Some(reason), true) => format!("{reason} (you also pressed Stop)"),
        (Some(reason), false) => reason.to_string(),
        (None, true) => "you stopped it".to_string(),
        (None, false) => "the receipt does not record why".to_string(),
    }
}

impl super::App {
    /// Settles an exact-duplicate quarantine Apply from its receipt.
    pub(super) fn duplicate_applied(&mut self, id: u64, record: DuplicateRepairRecord) {
        let cancelled = self.job_was_cancelled(id);
        let outcome = classify(&record.transaction, cancelled);
        self.repair_job = None;
        // Night Watch S06-07: a result that a move made stale is never offered
        // again. After a complete move of single files, only groups that hold
        // (or are linked from) a file the transaction names are stale; the rest
        // stay, marked as the previous check's, and are proven again from disk
        // at their own preview and Apply. Anything else (a stop, a failure, a
        // refusal, or a disc set, whose other files depend on it) drops them all.
        let single_files = self.repair_preview.as_ref().is_some_and(|preview| {
            preview.group.multi_file == MultiFileProtection::NotMultiFile
                && preview.proposals.len() == record.transaction.entries.len()
                && preview
                    .proposals
                    .iter()
                    .zip(&record.transaction.entries)
                    .all(|(proposal, entry)| proposal.source_path == entry.source_path)
        });
        let mut touched: HashSet<PathBuf> = HashSet::new();
        if let Some(preview) = &self.repair_preview {
            touched.extend(preview.group.members.iter().map(|m| m.path.clone()));
        }
        for entry in &record.transaction.entries {
            touched.insert(entry.source_path.clone());
            touched.insert(entry.destination_path.clone());
        }
        let report = self.duplicate_report.take();
        self.forget_duplicate_results();
        if outcome.is_complete() && single_files {
            self.duplicate_report = report.and_then(|r| r.without_groups_holding(&touched));
        }
        self.repair_history.push(record);
        self.repair_result = Some(outcome.message());
        self.activity
            .settle(id, outcome.message(), outcome.settled());
    }

    /// Drops every duplicate result, preview and the problems built from them.
    pub(super) fn forget_duplicate_results(&mut self) {
        if let Some(report) = self.duplicate_report.take() {
            super::free_later::free(report);
        }
        self.repair_preview = None;
        self.repair_confirm = false;
        if let Some(summary) = self.problem_summary.take() {
            super::free_later::free_shared(summary);
        }
        // One being built now describes what is being dropped here.
        self.problem_summary_job = None;
        self.problem_selected = None;
        self.duplicate_review.view = None;
        // What the library knows is looked up again when the page is shown.
        self.duplicate_review.asked_known = false;
        self.forget_zip_loose_results();
    }

    fn job_was_cancelled(&self, id: u64) -> bool {
        self.activity
            .jobs
            .get(&id)
            .and_then(|job| job.cancel.as_ref())
            .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed))
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use archivefs_core::dat::rename_apply::model::{ObjectIdentity, ObjectKind, TransactionEntry};
    use std::path::PathBuf;

    fn entry(file: &str, state: EntryState, reason: Option<&str>) -> TransactionEntry {
        TransactionEntry {
            source_path: PathBuf::from(format!("/games/{file}")),
            destination_path: PathBuf::from(format!("/games/.emuwiz-quarantine/{file}")),
            original_basename: file.into(),
            proposed_basename: file.into(),
            identity: ObjectIdentity {
                size_bytes: 1,
                modified_unix: 1,
                kind: ObjectKind::RegularFile,
                ino: 1,
                dev: 1,
                freshness: None,
            },
            operation: Default::default(),
            preflight_passed: true,
            preflight_failures: Vec::new(),
            state,
            failure_reason: reason.map(str::to_string),
            applied_at_unix: (state == EntryState::Applied).then_some(1),
            rolled_back_at_unix: None,
            unknown: Default::default(),
        }
    }

    pub(in crate::gui_v2) fn transaction(
        state: TransactionState,
        entries: Vec<TransactionEntry>,
    ) -> RenameTransaction {
        RenameTransaction {
            transaction_id: "dup-test".into(),
            plan_generation: 1,
            classifier_version: None,
            created_at_unix: 1,
            source_scan_root: "/games".into(),
            state,
            entries,
            created_directories: Vec::new(),
            recovery_resolution: None,
            recovery_resolved_at_unix: None,
            unknown: Default::default(),
        }
    }

    pub(in crate::gui_v2) fn partial_failure() -> RenameTransaction {
        transaction(
            TransactionState::ApplyFailed,
            vec![
                entry("a.bin", EntryState::Applied, None),
                entry(
                    "b.bin",
                    EntryState::ApplyFailed,
                    Some("'/games/b.bin' changed since the check"),
                ),
                entry("c.bin", EntryState::Planned, None),
            ],
        )
    }

    #[test]
    fn a_fully_applied_receipt_is_a_move() {
        let t = transaction(
            TransactionState::Applied,
            vec![
                entry("a.bin", EntryState::Applied, None),
                entry("b.bin", EntryState::Applied, None),
            ],
        );
        let outcome = classify(&t, false);
        assert_eq!(outcome, QuarantineOutcome::Moved { count: 2 });
        assert!(outcome.is_complete());
        assert!(matches!(outcome.settled(), Settled::Done));
        assert!(outcome.message().starts_with("Moved 2 file(s)"));
    }

    #[test]
    fn a_partial_failure_names_the_counts_and_the_reason() {
        let outcome = classify(&partial_failure(), false);
        assert_eq!(
            outcome,
            QuarantineOutcome::StoppedPartway {
                applied: 1,
                total: 3,
                reason: Some("'/games/b.bin' changed since the check".into()),
                cancelled: false,
            }
        );
        let message = outcome.message();
        assert!(message.contains("moved 1 of 3"), "{message}");
        assert!(message.contains("changed since the check"), "{message}");
        assert!(!message.starts_with("Moved"), "{message}");
        assert!(matches!(outcome.settled(), Settled::Failed(_)));
    }

    #[test]
    fn a_failure_before_any_move_says_nothing_was_moved() {
        let t = transaction(
            TransactionState::ApplyFailed,
            vec![entry(
                "a.bin",
                EntryState::ApplyFailed,
                Some("destination exists"),
            )],
        );
        let outcome = classify(&t, false);
        assert!(matches!(outcome, QuarantineOutcome::NothingMoved { .. }));
        assert!(
            outcome
                .message()
                .starts_with("Nothing was moved: destination exists")
        );
        assert!(matches!(outcome.settled(), Settled::Failed(_)));
    }

    pub(in crate::gui_v2) fn cancelled_between_entries() -> RenameTransaction {
        transaction(
            TransactionState::ApplyFailed,
            vec![
                entry("a.bin", EntryState::Applied, None),
                entry("b.bin", EntryState::Planned, None),
            ],
        )
    }

    #[test]
    fn a_cancel_between_entries_is_stopped_not_failed() {
        let outcome = classify(&cancelled_between_entries(), true);
        assert!(matches!(outcome.settled(), Settled::Stopped));
        assert!(outcome.message().contains("you stopped it"));
        assert!(!outcome.message().contains("put back from History"));
    }

    #[test]
    fn a_late_stop_press_never_hides_the_recorded_failure() {
        let outcome = classify(&partial_failure(), true);
        assert!(matches!(outcome.settled(), Settled::Failed(_)));
        let message = outcome.message();
        assert!(message.contains("changed since the check"), "{message}");
        assert!(message.contains("you also pressed Stop"), "{message}");
    }

    #[test]
    fn a_missing_reason_is_not_invented() {
        let t = transaction(
            TransactionState::ApplyFailed,
            vec![entry("a.bin", EntryState::ApplyFailed, None)],
        );
        let message = classify(&t, false).message();
        assert!(message.contains("does not record why"), "{message}");
        assert!(!message.contains("no longer matched"), "{message}");
    }

    #[test]
    fn an_applied_state_with_an_unapplied_entry_is_not_trusted_as_complete() {
        // A receipt whose state and entries disagree never reads as "Moved".
        let t = transaction(
            TransactionState::Applied,
            vec![
                entry("a.bin", EntryState::Applied, None),
                entry("b.bin", EntryState::Planned, None),
            ],
        );
        assert!(!classify(&t, false).is_complete());
    }
}
