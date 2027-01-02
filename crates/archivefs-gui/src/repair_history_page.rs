//! The Repair History page.
//!
//! Answers, for every rename transaction EmuWiz has ever journaled through
//! [`archivefs_core::dat::rename_apply`] (which the Repair Center's executor
//! and journal reuse verbatim - see [`archivefs_core::repair::execute`]):
//! what changed, whether it was verified, whether anything was rolled back,
//! and whether it can still be safely undone.
//!
//! # No second rollback implementation
//!
//! This module never calls `std::fs::rename`, `std::fs::remove_file`, or
//! `std::fs::copy`, and never re-implements identity checking, no-clobber
//! renaming, or crash reconciliation. Every read comes from
//! [`archivefs_core::dat::rename_apply::list_journals`] (re-read from disk on
//! every refresh, never trusted from a prior in-memory copy) and every
//! mutation uses the same shared rollback engine as DAT Sources. CHD output
//! journals first pass through the optical conversion core, which restores
//! the paired originals before permitting output rollback. "Can I undo this safely?" is
//! answered by [`archivefs_core::dat::rename_apply::RenameTransaction::is_rollbackable`],
//! a core predicate rather than a GUI guess, and every fail-closed check
//! (changed identity, an occupied original path, an ambiguous in-flight
//! entry) is enforced inside `rollback_transaction` itself; this page only
//! renders whatever it reports.
//!
//! # Every journal in the directory, not just Repair Center's
//!
//! The journal format carries no "which feature produced this" tag - a
//! transaction from Repair Center's `apply_saved_plan_selected` and one from
//! the DAT Sources page's own rename apply are the same
//! [`RenameTransaction`] type in the same directory. This page shows all of
//! them truthfully rather than inventing a provenance field to filter by.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, TryRecvError};

use archivefs_core::dat::rename_apply::{
    EntryState, RecoveryCleanupClassification, RecoveryHistoryState, RenameTransaction,
    RollbackOutcome, RollbackResult, TransactionSummary, archive_recovery_transaction,
    archive_recovery_transactions, classify_recovery_cleanup, journal_path, list_journals,
    load_recovery_history_state, read_journal, reconcile_recovery, remove_journal,
};
use archivefs_core::repair::execute::{
    RepairReverifyEntry, RepairReverifyOutcome, reverify_transaction,
};
use eframe::egui;

use crate::ui::{components as widgets, theme};

mod background;
pub(crate) mod presentation;

/// One pending "Undo" confirmation, frozen when the dialog opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UndoConfirmation {
    pub(crate) transaction_id: String,
    pub(crate) applied_count: usize,
}

/// The terminal message the background undo worker sends back.
enum UndoMessage {
    /// `rollback_transaction` returned - which does not by itself mean full
    /// success; see [`RollbackOutcome::result`].
    Done(Box<RollbackOutcome>),
    /// `rollback_transaction` itself could not complete (e.g. the journal
    /// could not be written).
    Failed(String),
}

/// The running background undo job.
struct UndoJob {
    messages: Receiver<UndoMessage>,
}

/// The page's authoritative state.
pub(crate) struct RepairHistoryPageState {
    background_ui: bool,
    io_job: Option<Receiver<Self>>,
    io_error: Option<String>,
    reverifications: std::collections::BTreeMap<String, Vec<RepairReverifyEntry>>,
    /// Where transaction journals live. Never the saved/loaded snapshot in
    /// `transactions` - every refresh re-reads this directory.
    journal_dir: PathBuf,
    /// Set when the data folder (and so the journal folder) could not be
    /// resolved: every journal read, reconcile, Undo, removal and archive on
    /// this page then refuses with this text. There is no fallback folder.
    journal_dir_unavailable: Option<String>,
    /// The journal directory's transactions, most recent first. Reloaded
    /// wholesale by [`Self::refresh`]; never mutated piecemeal in memory.
    pub(crate) transactions: Vec<RenameTransaction>,
    /// Journals that exist but could not be parsed. Surfaced, never hidden or
    /// silently dropped.
    pub(crate) load_problems: Vec<String>,
    /// Each listed journal checked against its independent seal (read only).
    pub(crate) seal_status:
        std::collections::BTreeMap<String, archivefs_core::dat::rename_apply::seal::SealCheck>,
    /// Records from pre-seal folders: shown read-only, never undone.
    pub(crate) legacy_evidence: Vec<archivefs_core::dat::rename_apply::seal::JournalEvidence>,
    /// The transaction id whose details panel is open, if any.
    pub(crate) details_id: Option<String>,
    /// A pending "Undo" confirmation, frozen when the dialog opens.
    pub(crate) undo_confirm: Option<UndoConfirmation>,
    undo_confirm_focus_cancel: bool,
    undo_job: Option<UndoJob>,
    pub(crate) undo_running: bool,
    /// The last undo attempt's result, when the worker actually ran.
    pub(crate) undo_outcome: Option<RollbackOutcome>,
    /// The last undo attempt's error, when the worker itself could not
    /// complete (distinct from a reported partial/failed rollback, which
    /// lands in `undo_outcome` instead - see [`RollbackResult`]).
    pub(crate) undo_error: Option<String>,
    /// Set when the user asked to clear completed history; holds the exact
    /// transaction ids that will be removed, frozen at the moment the
    /// confirmation opened so a concurrent refresh can never silently widen
    /// what gets deleted.
    pub(crate) clear_confirm: Option<Vec<String>>,
    /// The outcome of the last "Clear completed history" run: how many
    /// journals were actually removed, and any that failed to delete.
    pub(crate) clear_outcome: Option<ClearHistoryOutcome>,
    /// Durable archive markers for records hidden from the active attention
    /// surface. The journals themselves remain in `transactions`.
    pub(crate) archive_state: RecoveryHistoryState,
    pub(crate) archive_state_error: Option<String>,
    /// Frozen ids awaiting explicit bulk-archive confirmation.
    pub(crate) archive_confirm: Option<Vec<String>>,
    pub(crate) archive_outcome: Option<ArchiveHistoryOutcome>,
    /// Whether the list includes archived records. Off by default so the
    /// normal page stays focused on current attention and recovery work.
    pub(crate) show_archived: bool,
    /// Narrow the list to stale records after “Review stale records”.
    pub(crate) stale_only: bool,
    /// When true (the default), transactions with nothing left to undo -
    /// [`RenameTransaction::is_rollbackable`] is false - are hidden from the
    /// list. Purely a display filter: `transactions` itself is never
    /// touched, so "Clear completed history" and "Undo" keep working on
    /// hidden rows exactly as before.
    pub(crate) hide_settled: bool,
    /// Free-text filter matched against the transaction id and each entry's
    /// original/proposed basenames. Empty matches everything.
    pub(crate) search_query: String,
    pub(crate) presentation: presentation::Snapshot,
}

/// The result of removing every provably-safe-to-remove transaction's
/// journal.
#[derive(Debug, Clone, Default)]
pub(crate) struct ClearHistoryOutcome {
    pub(crate) removed: usize,
    pub(crate) failed: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ArchiveHistoryOutcome {
    pub(crate) archived: usize,
    pub(crate) rejected: Vec<String>,
}

impl RepairHistoryPageState {
    /// Loads history from the default journal directory (the same one the
    /// Repair Center executor and the DAT Sources page's rollback both use).
    pub(crate) fn load() -> Self {
        Self::load_with_journal_resolver(
            archivefs_core::dat::rename_apply::default_rename_transaction_dir,
        )
    }

    /// [`Self::load`] with only the journal-folder resolver injected, so a
    /// test can drive the production load path with a failing resolver. When
    /// it fails, nothing is read, reconciled or removed anywhere: no folder
    /// relative to the working directory is ever used.
    fn load_with_journal_resolver<E: std::fmt::Display>(
        resolve_journal_dir: impl FnOnce() -> Result<PathBuf, E>,
    ) -> Self {
        match archivefs_core::dat::rename_apply::journal::journal_dir_or_refusal(
            resolve_journal_dir(),
        ) {
            Ok(journal_dir) => Self::load_with_journal_dir(journal_dir),
            Err(refusal) => {
                let mut state = Self::empty(PathBuf::new());
                state.archive_state_error = Some(refusal.clone());
                state.journal_dir_unavailable = Some(refusal);
                state
            }
        }
    }

    /// Loads history from an explicit journal directory. Exists so tests
    /// (and any future caller that already knows the directory) never
    /// depend on resolving the real user data directory.
    pub(crate) fn load_with_journal_dir(journal_dir: PathBuf) -> Self {
        let mut state = Self::empty(journal_dir);
        state.refresh();
        state
    }

    fn empty(journal_dir: PathBuf) -> Self {
        Self {
            background_ui: false,
            io_job: None,
            io_error: None,
            reverifications: Default::default(),
            journal_dir,
            journal_dir_unavailable: None,
            transactions: Vec::new(),
            load_problems: Vec::new(),
            seal_status: Default::default(),
            legacy_evidence: Vec::new(),
            details_id: None,
            undo_confirm: None,
            undo_confirm_focus_cancel: false,
            undo_job: None,
            undo_running: false,
            undo_outcome: None,
            undo_error: None,
            clear_confirm: None,
            clear_outcome: None,
            archive_state: RecoveryHistoryState::default(),
            archive_state_error: None,
            archive_confirm: None,
            archive_outcome: None,
            show_archived: false,
            stale_only: false,
            hide_settled: true,
            search_query: String::new(),
            presentation: presentation::Snapshot::default(),
        }
    }

    /// Re-reads every journal from disk. Never relies on the in-memory
    /// `transactions` from a prior call - the whole point of "history" is
    /// that it reflects what actually happened, including from another
    /// process or a previous session.
    ///
    /// Any transaction left with an in-flight (`Applying`/`RollingBack`)
    /// entry by a crash is reconciled against the filesystem first, via the
    /// exact same read-only-to-files [`reconcile_recovery`] the DAT Sources
    /// page's own recovery pass already calls - never a second
    /// implementation of that classification.
    pub(crate) fn refresh(&mut self) {
        if self.journal_dir_unavailable.is_some() {
            return;
        }
        if self.background_ui {
            self.start_io(Self::refresh);
            return;
        }
        match load_recovery_history_state(&self.journal_dir) {
            Ok(archive_state) => {
                self.archive_state = archive_state;
                self.archive_state_error = None;
            }
            Err(error) => {
                // Fail closed: a damaged visibility index must not hide any
                // journal or enable an archive action.
                self.archive_state = RecoveryHistoryState::default();
                self.archive_state_error = Some(error);
            }
        }
        let (mut transactions, problems) = list_journals(&self.journal_dir);
        for transaction in &mut transactions {
            let needs_reconciliation = transaction
                .entries
                .iter()
                .any(|entry| matches!(entry.state, EntryState::Applying | EntryState::RollingBack));
            if needs_reconciliation {
                let _ = reconcile_recovery(transaction, &self.journal_dir);
            }
        }
        transactions.sort_by(|a, b| {
            b.created_at_unix
                .cmp(&a.created_at_unix)
                .then_with(|| b.transaction_id.cmp(&a.transaction_id))
        });
        self.reverifications = transactions
            .iter()
            .map(|t| (t.transaction_id.clone(), reverify_transaction(t)))
            .collect();
        // Read only: seals are checked and legacy folders listed; nothing is
        // rewritten, sealed or moved to display them.
        self.seal_status = transactions
            .iter()
            .map(|t| {
                (
                    t.transaction_id.clone(),
                    archivefs_core::dat::rename_apply::seal::verify(
                        &self.journal_dir,
                        &t.transaction_id,
                    ),
                )
            })
            .collect();
        let legacy_dirs = archivefs_core::dat::rename_apply::seal::recognised_legacy_dirs();
        self.legacy_evidence = archivefs_core::dat::rename_apply::seal::history_evidence(
            &self.journal_dir,
            &legacy_dirs,
        )
        .into_iter()
        .filter(|item| item.legacy_namespace)
        .collect();
        self.transactions = transactions;
        self.load_problems = problems;
        let cleanups = self
            .transactions
            .iter()
            .map(|transaction| {
                (
                    transaction.transaction_id.clone(),
                    classify_recovery_cleanup(transaction),
                )
            })
            .collect::<Vec<_>>();
        self.presentation = presentation::Snapshot::build(&self.transactions, &cleanups);
    }

    pub(crate) fn transaction_by_id(&self, transaction_id: &str) -> Option<&RenameTransaction> {
        self.transactions
            .iter()
            .find(|transaction| transaction.transaction_id == transaction_id)
    }

    pub(crate) fn set_details(&mut self, transaction_id: Option<String>) {
        self.details_id = transaction_id;
    }

    /// Whether "Undo" may be invoked right now for this transaction: it is
    /// still in the loaded history, the core proves it is reversible
    /// ([`RenameTransaction::is_rollbackable`]), and no undo is already
    /// running.
    pub(crate) fn can_undo(&self, transaction_id: &str) -> bool {
        !self.undo_running
            && self
                .transaction_by_id(transaction_id)
                .is_some_and(RenameTransaction::is_rollbackable)
            && self.seal_refusal(transaction_id).is_none()
    }

    /// Why ordinary Undo is unavailable for a journal whose seal does not
    /// verify (legacy, missing, changed or unreadable).
    pub(crate) fn seal_refusal(&self, transaction_id: &str) -> Option<String> {
        match self.seal_status.get(transaction_id) {
            Some(check) if check.trusted() => None,
            Some(check) => Some(check.refusal().unwrap_or_else(|| {
                "This record has no verified seal; ordinary Undo is unavailable.".into()
            })),
            None => Some("This record has not been checked against its seal yet.".into()),
        }
    }

    /// Whether a background undo job is in flight.
    pub(crate) fn is_undo_running(&self) -> bool {
        self.undo_job.is_some()
    }

    /// Opens the confirmation dialog, freezing the transaction id and its
    /// applied count. A no-op when `can_undo` does not hold for it.
    pub(crate) fn open_undo_confirmation(&mut self, transaction_id: &str) {
        if !self.can_undo(transaction_id) {
            return;
        }
        let Some(transaction) = self.transaction_by_id(transaction_id) else {
            return;
        };
        self.undo_confirm = Some(UndoConfirmation {
            transaction_id: transaction.transaction_id.clone(),
            applied_count: transaction.applied_count(),
        });
        self.undo_confirm_focus_cancel = true;
    }

    /// Dismisses the confirmation dialog without undoing anything.
    pub(crate) fn cancel_undo_confirmation(&mut self) {
        self.undo_confirm = None;
    }

    /// Confirms the pending undo: spawns the background worker for exactly
    /// the frozen transaction id, then closes the dialog.
    pub(crate) fn confirm_undo(&mut self) {
        let Some(confirmation) = self.undo_confirm.take() else {
            return;
        };
        if self.undo_running {
            return;
        }
        self.spawn_undo(confirmation.transaction_id);
    }

    /// Spawns the background undo worker. The GUI never mutates the
    /// filesystem itself: this re-reads the journal fresh from disk (never
    /// trusting the in-memory row a stale frame might still be showing) and
    /// hands it to the feature-aware journal Undo route on a dedicated thread, relaying
    /// only the result back.
    fn spawn_undo(&mut self, transaction_id: String) {
        if self.undo_job.is_some() {
            return;
        }
        if let Some(refusal) = &self.journal_dir_unavailable {
            self.undo_error = Some(refusal.clone());
            return;
        }
        let journal_dir = self.journal_dir.clone();
        let Some(path) = journal_path(&journal_dir, &transaction_id) else {
            self.undo_error = Some(format!(
                "transaction id '{transaction_id}' cannot name a journal file"
            ));
            return;
        };

        let (sender, messages) = std::sync::mpsc::channel();
        // Never exposed to cancellation in this slice; still required by
        // the rollback executor's signature.
        let cancel = AtomicBool::new(false);

        std::thread::spawn(move || {
            // Its journal writes pause for a closed writer gate as Rename
            // Games' do (a few seconds only; this page has no Cancel).
            let _paused = archivefs_core::dat::rename_apply::gate_pause::install(
                archivefs_core::dat::rename_apply::gate_pause::GatePause::default(),
            );
            use archivefs_core::dat::rom_organisation::playlist_follow as follow;
            // Playlists, artwork and gamelists then match what is on disk,
            // for every step (History records what they did).
            let follow_back = || {
                let home = (!cfg!(test)).then(follow::home_folder).flatten();
                let all: Vec<String> =
                    follow::bulk_transactions(&journal_dir, std::slice::from_ref(&transaction_id))
                        .iter()
                        .map(|transaction| transaction.transaction_id.clone())
                        .collect();
                follow::finish_follows(home.as_deref(), &journal_dir, Some(&all));
            };
            let mut transaction = match read_journal(&path) {
                Ok(transaction) => transaction,
                Err(error) => {
                    let _ =
                        sender.send(UndoMessage::Failed(format!("journal unreadable: {error}")));
                    return;
                }
            };
            // A step of a bulk rename: one Undo puts every step back.
            if archivefs_core::dat::rom_organisation::game_rename::rename_group_of(&transaction)
                .is_some()
            {
                let message = match archivefs_core::dat::rom_organisation::game_rename::undo_rename_groups(
                    &journal_dir,
                    std::slice::from_ref(&transaction.transaction_id),
                    &cancel,
                ) {
                    Ok(_) => match read_journal(&path) {
                        Ok(transaction) => UndoMessage::Done(Box::new(RollbackOutcome {
                            result: archivefs_core::dat::rename_apply::RollbackResult::FullyRolledBack,
                            transaction,
                        })),
                        Err(error) => UndoMessage::Failed(format!("journal unreadable: {error}")),
                    },
                    Err(why) => UndoMessage::Failed(why),
                };
                follow_back();
                let _ = sender.send(message);
                return;
            }
            let result = crate::optical_conversion_page::rollback_journal_transaction(
                &mut transaction,
                &journal_dir,
                &cancel,
            );
            let message = match result {
                Ok(outcome) => UndoMessage::Done(Box::new(outcome)),
                Err(error) => UndoMessage::Failed(error),
            };
            follow_back();
            let _ = sender.send(message);
        });

        self.undo_job = Some(UndoJob { messages });
        self.undo_running = true;
        self.undo_outcome = None;
        self.undo_error = None;
    }

    /// Drains the background undo job's channel, if one is running. Returns
    /// whether anything changed (so the caller can request a repaint).
    ///
    /// History is refreshed from disk whenever the job settles, regardless
    /// of the outcome: even a partial or failed rollback attempt durably
    /// updates the journal, so the safest default is to always reflect
    /// exactly what is on disk afterward.
    pub(crate) fn poll_undo(&mut self) -> bool {
        let Some(job) = self.undo_job.as_mut() else {
            return false;
        };
        match job.messages.try_recv() {
            Ok(message) => {
                self.undo_job = None;
                self.undo_running = false;
                match message {
                    UndoMessage::Done(outcome) => {
                        self.undo_outcome = Some(*outcome);
                        self.undo_error = None;
                    }
                    UndoMessage::Failed(error) => {
                        self.undo_error = Some(error);
                        self.undo_outcome = None;
                    }
                }
                self.refresh();
                true
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                self.undo_job = None;
                self.undo_running = false;
                self.undo_error = Some("Undo worker stopped without a result. Completion is unknown; retain the journal and inspect recovery before retrying.".into());
                self.refresh();
                true
            }
        }
    }

    /// The transactions "Clear completed history" would remove: every one
    /// [`RenameTransaction::is_rollbackable`] reports as *not* rollbackable -
    /// the exact same core predicate `can_undo` already trusts, just
    /// inverted. This never touches a transaction that still has applied
    /// entries awaiting rollback, or one left interrupted by a crash and
    /// needing recovery; both remain `is_rollbackable() == true` and are
    /// never included here (2026-08-22, live-QA Phase 8).
    pub(crate) fn clearable_transaction_ids(&self) -> Vec<String> {
        self.transactions
            .iter()
            .filter(|transaction| !transaction.is_rollbackable())
            .map(|transaction| transaction.transaction_id.clone())
            .collect()
    }

    /// Opens the "Clear completed history" confirmation, freezing exactly
    /// which transaction ids will be removed. A no-op when there is nothing
    /// clearable.
    pub(crate) fn open_clear_confirmation(&mut self) {
        let ids = self.clearable_transaction_ids();
        if ids.is_empty() {
            return;
        }
        self.clear_confirm = Some(ids);
    }

    /// Dismisses the "Clear completed history" confirmation without
    /// removing anything.
    pub(crate) fn cancel_clear_confirmation(&mut self) {
        self.clear_confirm = None;
    }

    /// Removes exactly the frozen set of journals from the confirmation,
    /// re-checking each one is still not rollbackable immediately before
    /// deleting it (in case something changed the on-disk state since the
    /// dialog opened - e.g. another process). Always refreshes from disk
    /// afterward.
    pub(crate) fn confirm_clear(&mut self) {
        if let Some(refusal) = &self.journal_dir_unavailable {
            self.clear_confirm = None;
            self.clear_outcome = Some(ClearHistoryOutcome {
                removed: 0,
                failed: vec![refusal.clone()],
            });
            return;
        }
        if self.background_ui {
            self.start_io(Self::confirm_clear);
            return;
        }
        let Some(ids) = self.clear_confirm.take() else {
            return;
        };
        let mut outcome = ClearHistoryOutcome::default();
        for transaction_id in &ids {
            let still_safe = self
                .transaction_by_id(transaction_id)
                .is_none_or(|transaction| !transaction.is_rollbackable());
            if !still_safe {
                outcome
                    .failed
                    .push(format!("{transaction_id}: no longer safe to remove"));
                continue;
            }
            match remove_journal(&self.journal_dir, transaction_id) {
                Ok(()) => outcome.removed += 1,
                Err(error) => outcome.failed.push(format!("{transaction_id}: {error}")),
            }
        }
        self.clear_outcome = Some(outcome);
        self.refresh();
    }

    /// Stale records that are not already archived. Classification is
    /// repeated from the current in-memory journal snapshot for display; the
    /// archive operation re-reads each journal and rechecks it before writing.
    pub(crate) fn stale_transaction_ids(&self) -> Vec<String> {
        if self.archive_state_error.is_some() {
            return Vec::new();
        }
        self.transactions
            .iter()
            .filter(|transaction| {
                !self
                    .archive_state
                    .archived_transaction_ids
                    .contains(&transaction.transaction_id)
                    && self
                        .presentation
                        .for_id(&transaction.transaction_id)
                        .is_some_and(|row| row.cleanup.is_stale())
            })
            .map(|transaction| transaction.transaction_id.clone())
            .collect()
    }

    pub(crate) fn is_archived(&self, transaction_id: &str) -> bool {
        self.archive_state
            .archived_transaction_ids
            .contains(transaction_id)
    }

    /// Archives one stale record immediately. This only changes the visibility
    /// sidecar; the core re-reads and rechecks the journal before doing so.
    pub(crate) fn archive_one(&mut self, transaction_id: &str) {
        if let Some(refusal) = &self.journal_dir_unavailable {
            self.archive_state_error = Some(refusal.clone());
            return;
        }
        if self.background_ui {
            let id = transaction_id.to_owned();
            self.start_io(move |state| state.archive_one(&id));
            return;
        }
        if self.archive_state_error.is_some() {
            return;
        }
        match archive_recovery_transaction(&self.journal_dir, transaction_id) {
            Ok(archive_state) => {
                self.archive_state = archive_state;
                self.archive_outcome = Some(ArchiveHistoryOutcome {
                    archived: 1,
                    rejected: Vec::new(),
                });
                self.refresh();
            }
            Err(error) => {
                self.archive_outcome = Some(ArchiveHistoryOutcome {
                    archived: 0,
                    rejected: vec![format!("{transaction_id}: {error}")],
                });
            }
        }
    }

    pub(crate) fn open_archive_confirmation(&mut self) {
        let ids = self.stale_transaction_ids();
        if !ids.is_empty() {
            self.archive_confirm = Some(ids);
        }
    }

    pub(crate) fn cancel_archive_confirmation(&mut self) {
        self.archive_confirm = None;
    }

    /// Confirms bulk archive for the exact frozen set. Each id is rechecked by
    /// the core, so a record that became actionable remains visible.
    pub(crate) fn confirm_archive(&mut self) {
        if self.journal_dir_unavailable.is_some() {
            self.archive_confirm = None;
            return;
        }
        if self.background_ui {
            self.start_io(Self::confirm_archive);
            return;
        }
        let Some(ids) = self.archive_confirm.take() else {
            return;
        };
        let before = self.archive_state.archived_transaction_ids.len();
        match archive_recovery_transactions(&self.journal_dir, &ids) {
            Ok((archive_state, rejected)) => {
                let archived = archive_state
                    .archived_transaction_ids
                    .len()
                    .saturating_sub(before);
                self.archive_state = archive_state;
                self.archive_outcome = Some(ArchiveHistoryOutcome { archived, rejected });
            }
            Err(error) => {
                self.archive_outcome = Some(ArchiveHistoryOutcome {
                    archived: 0,
                    rejected: vec![error],
                });
            }
        }
        self.refresh();
    }
}

// ---------------------------------------------------------------------------
// Filtering (display-only - never mutates `transactions`)
// ---------------------------------------------------------------------------

/// Whether a transaction has nothing left to undo, by the exact same
/// predicate [`RepairHistoryPageState::can_undo`] and "Clear completed
/// history" already trust.
fn is_settled(transaction: &RenameTransaction) -> bool {
    !transaction.is_rollbackable()
}

/// Whether `query` (already expected lowercase, empty meaning "match
/// everything") appears in the transaction id or any entry's basenames.
/// Never inspects full paths, so this stays cheap even for a transaction
/// with many entries.
fn transaction_matches_search(transaction: &RenameTransaction, query_lower: &str) -> bool {
    if query_lower.is_empty() {
        return true;
    }
    if transaction
        .transaction_id
        .to_lowercase()
        .contains(query_lower)
    {
        return true;
    }
    transaction.entries.iter().any(|entry| {
        entry.original_basename.to_lowercase().contains(query_lower)
            || entry.proposed_basename.to_lowercase().contains(query_lower)
    })
}

/// The transaction ids to actually draw, in their existing (most-recent
/// first) order, after applying "hide settled" and the search box. A pure
/// read over `transactions` - it never reorders or mutates the underlying
/// list, so Undo/Details/Clear keep acting on the real data regardless of
/// what the filter currently hides.
fn visible_transaction_ids(
    transactions: &[RenameTransaction],
    hide_settled: bool,
    search_query: &str,
) -> Vec<String> {
    let query_lower = search_query.to_lowercase();
    transactions
        .iter()
        .filter(|transaction| !(hide_settled && is_settled(transaction)))
        .filter(|transaction| transaction_matches_search(transaction, &query_lower))
        .map(|transaction| transaction.transaction_id.clone())
        .collect()
}

/// What one Apply renamed in several steps shows as one row: the newest step
/// stands for it, the older steps are hidden behind it.
fn hidden_group_step(state: &RepairHistoryPageState, id: &str) -> bool {
    use archivefs_core::dat::rom_organisation::game_rename::{
        in_order_of_rename, rename_operation_of,
    };
    let Some(operation) = state.transaction_by_id(id).and_then(rename_operation_of) else {
        return false;
    };
    let mut steps: Vec<_> = state
        .transactions
        .iter()
        .filter(|other| rename_operation_of(other).as_ref() == Some(&operation))
        .collect();
    in_order_of_rename(&mut steps);
    steps.last().is_some_and(|last| last.transaction_id != id)
}

pub(crate) fn state_visible_transaction_ids(state: &RepairHistoryPageState) -> Vec<String> {
    visible_transaction_ids(&state.transactions, false, &state.search_query)
        .into_iter()
        .filter(|id| {
            !state.hide_settled
                || state
                    .transaction_by_id(id)
                    .is_none_or(|transaction| !is_settled(transaction))
                || state
                    .presentation
                    .for_id(id)
                    .is_some_and(|row| row.tier == presentation::Tier::TechnicalInvalid)
        })
        .filter(|id| state.show_archived || !state.is_archived(id))
        .collect::<Vec<_>>()
        .into_iter()
        .filter(|id| !hidden_group_step(state, id))
        .filter(|id| {
            !state.stale_only
                || state
                    .presentation
                    .for_id(id)
                    .is_some_and(|row| row.cleanup.is_stale())
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

/// What [`reverify_transaction`] found for a transaction's still-applied
/// entries, in wording that cannot be misread as "the original source is
/// gone, which is expected after a rename". `reverify_transaction` only
/// ever inspects each entry's *destination* - the file the rename
/// produced - never the source, so "missing" here always means the
/// destination itself could not be found after having been marked
/// `Applied`: a genuine post-apply problem, never the normal, expected
/// disappearance of the pre-rename source path.
struct ReverifySummary {
    /// The one-line headline, safe to show without further context.
    headline: String,
    /// Present only when there is something to explain beyond the
    /// headline (a missing or changed destination); spells out that this
    /// is about the destination and is not a normal rename outcome.
    explanation: Option<String>,
    tone: widgets::StatusTone,
}

fn reverify_summary(entries: &[RepairReverifyEntry]) -> ReverifySummary {
    if entries.is_empty() {
        return ReverifySummary {
            headline: "Not applicable".to_string(),
            explanation: Some(
                "No entries in this transaction are currently applied, so there is nothing to \
                 re-check right now."
                    .to_string(),
            ),
            tone: widgets::StatusTone::Info,
        };
    }
    let total = entries.len();
    let verified = entries
        .iter()
        .filter(|entry| entry.outcome == RepairReverifyOutcome::Verified)
        .count();
    let missing = entries
        .iter()
        .filter(|entry| entry.outcome == RepairReverifyOutcome::Missing)
        .count();
    let changed = entries
        .iter()
        .filter(|entry| entry.outcome == RepairReverifyOutcome::Changed)
        .count();

    if verified == total {
        return ReverifySummary {
            headline: format!("{verified} of {total} destination file(s) verified"),
            explanation: None,
            tone: widgets::StatusTone::Success,
        };
    }

    let mut explanation_parts = Vec::new();
    if missing > 0 {
        explanation_parts.push(format!(
            "{missing} destination file(s) could not be found. This is not the pre-rename \
             source path (which is expected to be gone) - it is the file the rename itself \
             created, and its absence means the repair did not hold."
        ));
    }
    if changed > 0 {
        explanation_parts.push(format!(
            "{changed} destination file(s) have changed since the rename and no longer match \
             what was recorded."
        ));
    }
    ReverifySummary {
        headline: format!("{verified} of {total} destination file(s) verified"),
        explanation: Some(explanation_parts.join(" ")),
        tone: widgets::StatusTone::Blocked,
    }
}

/// The badge text for one entry's reverify outcome. Always names
/// "destination", never bare "missing"/"changed", so a single entry read in
/// isolation cannot be misread as describing the pre-rename source.
fn reverify_outcome_badge_label(outcome: RepairReverifyOutcome) -> &'static str {
    match outcome {
        RepairReverifyOutcome::Verified => "destination verified",
        RepairReverifyOutcome::Missing => "destination missing",
        RepairReverifyOutcome::Changed => "destination changed",
    }
}

/// The card's headline: the file(s) this transaction actually changed,
/// named directly rather than left behind an opaque id and counts. A
/// single-entry transaction names that one file; a multi-entry transaction
/// names the first entry and counts the rest - "Details" reveals every one.
fn transaction_headline(transaction: &RenameTransaction) -> String {
    let Some(first) = transaction.entries.first() else {
        return "No entries recorded".to_string();
    };
    if let Some(group) =
        archivefs_core::dat::rom_organisation::game_rename::rename_group_of(transaction)
    {
        return format!(
            "Renamed {} games in {} steps (step {} of {}); Undo puts every step back",
            group.games, group.of, group.step, group.of
        );
    }
    let headline = format!("{} -> {}", first.original_basename, first.proposed_basename);
    match transaction.entries.len() - 1 {
        0 => headline,
        remaining => format!("{headline}  ·  + {remaining} more"),
    }
}

/// Full source/destination paths for the headline's hover text - the
/// basenames shown on the card are the readable summary; the full paths
/// are one hover (or "Details") away, never lost.
fn transaction_headline_hover(transaction: &RenameTransaction) -> Option<String> {
    let first = transaction.entries.first()?;
    Some(format!(
        "{} -> {}",
        first.source_path.display(),
        first.destination_path.display()
    ))
}

fn rollback_status_tone(summary: &TransactionSummary) -> widgets::StatusTone {
    match summary.rollback {
        archivefs_core::dat::rename_apply::RollbackStatus::NotRequested => {
            widgets::StatusTone::Info
        }
        archivefs_core::dat::rename_apply::RollbackStatus::FullyRolledBack => {
            widgets::StatusTone::Success
        }
        archivefs_core::dat::rename_apply::RollbackStatus::PartiallyRolledBack => {
            widgets::StatusTone::Warning
        }
        archivefs_core::dat::rename_apply::RollbackStatus::RollbackFailed => {
            widgets::StatusTone::Blocked
        }
    }
}

/// Draws the page.
pub(crate) fn show_repair_history_page(
    ui: &mut egui::Ui,
    state: &mut RepairHistoryPageState,
    clipboard: &mut dyn crate::ClipboardBackend,
) {
    if state.show_background_status(ui) {
        return;
    }
    widgets::page_header_with_icon(
        ui,
        crate::ui::icons::HISTORY,
        "Repair History",
        "What EmuWiz changed on disk through the Repair Center, whether it was verified, and \
         whether it can still be undone.",
    );

    show_undo_confirmation_dialog(ui, state);
    show_clear_confirmation_dialog(ui, state);
    show_archive_confirmation_dialog(ui, state);
    if state.show_background_status(ui) {
        return;
    }

    widgets::card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            if widgets::action_button(ui, "Refresh", widgets::ActionStyle::Secondary, true)
                .clicked()
            {
                state.refresh();
            }
            let clearable = state.clearable_transaction_ids();
            if widgets::action_button(
                ui,
                "Clear completed history",
                widgets::ActionStyle::Secondary,
                !clearable.is_empty(),
            )
            .on_hover_text(
                "Removes only transactions with nothing left to undo - already rolled back, or \
                 never actually changed anything on disk. A transaction with applied changes \
                 still awaiting rollback is never touched.",
            )
            .clicked()
            {
                state.open_clear_confirmation();
            }
            ui.label(
                egui::RichText::new(if state.background_busy() {
                    "Checking records…".to_owned()
                } else {
                    format!("{} transaction(s)", state.transactions.len())
                })
                .color(theme::muted(ui)),
            );
        });
        ui.label(
            egui::RichText::new(
                "Journal and filesystem evidence are checked on refresh. Actions revalidate through the existing recovery backend.",
            )
            .color(theme::muted(ui)),
        );
    });

    if state.show_background_status(ui) {
        return;
    }

    if let Some(outcome) = &state.clear_outcome {
        ui.add_space(6.0);
        if outcome.failed.is_empty() {
            widgets::banner(
                ui,
                "History cleared",
                &format!(
                    "{} transaction{} with nothing left to undo {} removed.",
                    outcome.removed,
                    if outcome.removed == 1 { "" } else { "s" },
                    if outcome.removed == 1 { "was" } else { "were" }
                ),
                widgets::StatusTone::Success,
            );
        } else {
            widgets::failure_summary(
                ui,
                "clear_history_result",
                "Some history could not be cleared",
                Some("Anything not removed is left exactly as it was."),
                &outcome.failed.join("\n"),
            );
        }
    }

    let summary = state.presentation.summary.clone();
    widgets::card(ui, |ui| {
        ui.label(egui::RichText::new("Recovery and history").strong());
        ui.horizontal_wrapped(|ui| {
            for (label, value, tone) in [
                (
                    "Needs attention",
                    summary.needs_attention,
                    widgets::StatusTone::Warning,
                ),
                (
                    "Undo available",
                    summary.undo_available,
                    widgets::StatusTone::Info,
                ),
                (
                    "Historical transactions",
                    summary.historical,
                    widgets::StatusTone::Pending,
                ),
                (
                    "Technical journal issues",
                    summary.technical_issues,
                    widgets::StatusTone::Blocked,
                ),
            ] {
                widgets::status_badge(ui, format!("{label}: {value}"), tone);
            }
        });
        let stale_count = state.stale_transaction_ids().len();
        if stale_count > 0 {
            ui.horizontal_wrapped(|ui| {
                if widgets::action_button(
                    ui,
                    "Review stale records",
                    widgets::ActionStyle::Secondary,
                    true,
                )
                .clicked()
                {
                    state.stale_only = true;
                    state.hide_settled = false;
                    state.search_query.clear();
                }
                if widgets::action_button(
                    ui,
                    "Archive all stale records",
                    widgets::ActionStyle::Primary,
                    true,
                )
                .clicked()
                {
                    state.open_archive_confirmation();
                }
            });
        }
        if let Some(error) = &state.archive_state_error {
            ui.label(
                egui::RichText::new(format!(
                    "Archive state is unavailable; records stay visible: {error}"
                ))
                .small()
                .color(theme::muted(ui)),
            );
        }
    });

    if let Some(outcome) = &state.archive_outcome {
        ui.add_space(6.0);
        if outcome.rejected.is_empty() {
            widgets::banner(
                ui,
                "Stale records archived",
                &format!(
                    "{} record{} hidden from the active recovery view. Nothing on disk was changed.",
                    outcome.archived,
                    if outcome.archived == 1 {
                        " was"
                    } else {
                        "s were"
                    }
                ),
                widgets::StatusTone::Success,
            );
        } else {
            widgets::failure_summary(
                ui,
                "archive_recovery_result",
                "Some stale records stayed visible",
                Some("Records that became actionable or uncertain were not archived."),
                &outcome.rejected.join("\n"),
            );
        }
    }

    if !state.load_problems.is_empty() {
        ui.add_space(6.0);
        widgets::banner(
            ui,
            "Some journals could not be read",
            &format!(
                "{} journal file(s) could not be parsed. They are left on disk untouched; other \
                 history remains available.",
                state.load_problems.len()
            ),
            widgets::StatusTone::Warning,
        );
    }

    show_undo_result(ui, state);

    if !state.legacy_evidence.is_empty() {
        ui.add_space(6.0);
        widgets::banner(
            ui,
            "Legacy recovery records",
            &format!(
                "{} record(s) from before EmuWiz sealed its Undo records are shown below exactly \
                 as found. Automatic Undo is unavailable until each is reviewed; nothing here \
                 rewrites, moves or seals them.",
                state.legacy_evidence.len()
            ),
            widgets::StatusTone::Warning,
        );
        egui::CollapsingHeader::new(format!(
            "Legacy and unverified records ({})",
            state.legacy_evidence.len()
        ))
        .id_salt("repair_history_legacy_records")
        .show(ui, |ui| {
            for item in &state.legacy_evidence {
                let facts = item.transaction.as_ref().map(|t| {
                    format!(
                        "{} · {:?} · {} item(s) · recorded {}",
                        t.transaction_id,
                        t.state,
                        t.entries.len(),
                        t.created_at_unix
                    )
                });
                ui.label(egui::RichText::new(item.status.title()).strong());
                ui.label(facts.unwrap_or_else(|| item.status.explanation()));
                ui.label(
                    egui::RichText::new(item.file.display().to_string()).color(theme::muted(ui)),
                );
                ui.separator();
            }
        });
    }

    ui.add_space(8.0);
    if state.transactions.is_empty() {
        widgets::empty_state(
            ui,
            "No repair transactions found",
            "Nothing has been journaled in this directory yet.",
            None,
        );
        return;
    }

    // Filtering only earns its keep once there is actually a list to sift
    // through; a handful of transactions reads fine without it.
    if state.transactions.len() > 5
        || !state.archive_state.archived_transaction_ids.is_empty()
        || state.stale_only
    {
        widgets::card(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label("Search:");
                ui.add(
                    egui::TextEdit::singleline(&mut state.search_query)
                        .hint_text("file name or transaction id")
                        .desired_width(220.0),
                );
                ui.checkbox(
                    &mut state.hide_settled,
                    "Hide completed (nothing left to undo)",
                );
                ui.checkbox(&mut state.show_archived, "Show archived");
                if state.stale_only && ui.button("Show all records").clicked() {
                    state.stale_only = false;
                }
            });
        });
    }

    let ids = state_visible_transaction_ids(state);
    if ids.len() != state.transactions.len() {
        ui.label(
            egui::RichText::new(format!(
                "Showing {} of {} transaction(s).",
                ids.len(),
                state.transactions.len()
            ))
            .color(theme::muted(ui))
            .small(),
        );
    }
    if ids.is_empty() {
        widgets::empty_state(
            ui,
            "No matching transactions",
            "Nothing matches the current search and filter. Clear them to see everything.",
            None,
        );
        return;
    }
    for tier in [
        presentation::Tier::NeedsAttention,
        presentation::Tier::RecentChanges,
        presentation::Tier::History,
        presentation::Tier::TechnicalInvalid,
    ] {
        let tier_ids: Vec<&String> = ids
            .iter()
            .filter(|id| {
                state
                    .presentation
                    .for_id(id)
                    .map_or(tier == presentation::Tier::History, |row| row.tier == tier)
            })
            .collect();
        if tier_ids.is_empty() {
            continue;
        }
        let heading = match tier {
            presentation::Tier::NeedsAttention => "Needs attention",
            presentation::Tier::RecentChanges => "Recent changes",
            presentation::Tier::History => "History",
            presentation::Tier::TechnicalInvalid => "Technical issues",
        };
        ui.add_space(8.0);
        ui.label(egui::RichText::new(format!("{heading} ({})", tier_ids.len())).strong());
        for transaction_id in tier_ids {
            let Some(transaction) = state.transaction_by_id(transaction_id) else {
                continue;
            };
            let transaction = transaction.clone();
            show_transaction_row(ui, &transaction, state, clipboard);
        }
    }
}

fn show_transaction_row(
    ui: &mut egui::Ui,
    transaction: &RenameTransaction,
    state: &mut RepairHistoryPageState,
    clipboard: &mut dyn crate::ClipboardBackend,
) {
    let summary = TransactionSummary::from_transaction(transaction);
    let reverify = if state.background_ui {
        let Some(result) = state.reverifications.get(&transaction.transaction_id) else {
            ui.label("Verification unavailable. Refresh history before taking action.");
            return;
        };
        result.clone()
    } else {
        reverify_transaction(transaction)
    };
    let reverify_summary = reverify_summary(&reverify);
    let presentation = state
        .presentation
        .for_id(&transaction.transaction_id)
        .cloned();
    if state.background_ui && presentation.is_none() {
        ui.label("Recovery classification unavailable. Refresh history before taking action.");
        return;
    }
    let cleanup = presentation
        .as_ref()
        .map(|row| row.cleanup)
        .unwrap_or_else(|| classify_recovery_cleanup(transaction));
    let archived = state.is_archived(&transaction.transaction_id);

    ui.add_space(6.0);
    widgets::card(ui, |ui| {
        // Primary line: what actually changed - source/destination - not
        // the transaction id. A single-entry transaction names its one
        // file directly; a multi-entry one names the first and counts the
        // rest ("Details" below reveals every entry).
        ui.horizontal_wrapped(|ui| {
            widgets::status_badge(
                ui,
                presentation
                    .as_ref()
                    .map_or(transaction.state.label(), |row| row.headline),
                presentation.as_ref().map_or_else(
                    || rollback_status_tone(&summary),
                    |row| match row.tone {
                        presentation::Tone::Warning => widgets::StatusTone::Warning,
                        presentation::Tone::Info => widgets::StatusTone::Info,
                        presentation::Tone::Muted => widgets::StatusTone::Pending,
                        presentation::Tone::Technical => widgets::StatusTone::Warning,
                    },
                ),
            );
            let headline_label = ui.label(
                egui::RichText::new(transaction_headline(transaction))
                    .strong()
                    .size(15.0),
            );
            if let Some(hover) = transaction_headline_hover(transaction) {
                headline_label.on_hover_text(hover);
            }
            if archived {
                widgets::status_badge(ui, "Archived", widgets::StatusTone::Info);
            }
        });

        // Secondary technical metadata: transaction id and timestamp, kept
        // small and muted rather than leading the card.
        ui.label(
            egui::RichText::new(format!(
                "{} · {}",
                transaction.transaction_id,
                archivefs_core::format_unix_timestamp_utc(transaction.created_at_unix as i64)
            ))
            .small()
            .monospace()
            .color(theme::muted(ui)),
        );
        if let Some(presentation) = &presentation {
            ui.label(
                egui::RichText::new(presentation.detail)
                    .small()
                    .color(theme::muted(ui)),
            );
        }

        if let Some(guidance) = presentation::history_resume_guidance(transaction) {
            ui.label(
                egui::RichText::new(guidance)
                    .small()
                    .color(theme::muted(ui)),
            );
        }

        ui.label(
            egui::RichText::new(format!(
                "Requested {} · Applied {} · Failed {} · Skipped {} · Unresolved {} · Pending {}",
                summary.requested,
                summary.applied,
                summary.failed,
                summary.skipped,
                summary.unresolved,
                summary.pending
            ))
            .small()
            .color(theme::muted(ui)),
        );
        ui.label(
            egui::RichText::new(format!("Rollback: {}", summary.rollback.label()))
                .small()
                .color(theme::muted(ui)),
        );
        // The status badge above stays exactly what `state` truthfully says
        // (never rewritten to "Applied" or anything else) - this line adds
        // the user's own decision about the recovery prompt alongside it,
        // never in place of it.
        if let Some(resolution) = transaction.recovery_resolution {
            ui.label(
                egui::RichText::new(resolution.label())
                    .small()
                    .color(theme::success(ui)),
            );
        }

        // Reverify: the headline never says just "missing" - see
        // `reverify_summary`'s doc comment for why that reads as
        // ambiguous in a destructive/undo-capable history UI.
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new("Reverify:").small());
            widgets::status_badge(ui, &reverify_summary.headline, reverify_summary.tone);
        });
        if let Some(explanation) = &reverify_summary.explanation {
            ui.label(
                egui::RichText::new(explanation)
                    .small()
                    .color(theme::muted(ui)),
            );
        }

        ui.horizontal_wrapped(|ui| {
            let details_open = state.details_id.as_deref() == Some(&transaction.transaction_id);
            if widgets::action_button(
                ui,
                if details_open {
                    "Hide details"
                } else {
                    "Details"
                },
                widgets::ActionStyle::Quiet,
                true,
            )
            .clicked()
            {
                state.set_details(if details_open {
                    None
                } else {
                    Some(transaction.transaction_id.clone())
                });
            }

            let undoable = state.can_undo(&transaction.transaction_id)
                && matches!(cleanup, RecoveryCleanupClassification::Actionable)
                && presentation.as_ref().is_none_or(|row| row.actions.undo);
            let undo = widgets::action_button(
                ui,
                if state.undo_running {
                    "Undoing…"
                } else {
                    "Undo"
                },
                widgets::ActionStyle::Destructive,
                undoable,
            );
            let undo_clicked = undo.clicked();
            if !undoable {
                let hover = if state.undo_running {
                    "An undo is already running.".to_string()
                } else if let Some(refusal) = state.seal_refusal(&transaction.transaction_id) {
                    refusal
                } else {
                    "This transaction cannot be safely reversed (nothing applied, or it was \
                     already rolled back)."
                        .to_string()
                };
                undo.on_disabled_hover_text(hover);
            }
            if undo_clicked {
                state.open_undo_confirmation(&transaction.transaction_id);
                // The confirmation window is drawn at the top of the next
                // frame; without this the first click showed nothing until
                // something else (a second click) woke the page.
                ui.ctx().request_repaint();
            }
        });

        if !archived && let RecoveryCleanupClassification::Stale(reason) = cleanup {
            ui.separator();
            ui.label(
                egui::RichText::new(
                    "The recorded files are no longer where this transaction expected them.",
                )
                .strong(),
            );
            ui.label("Nothing will be changed.");
            ui.label(
                egui::RichText::new(format!("Reason: {}", reason.label()))
                    .small()
                    .color(theme::muted(ui)),
            );
            ui.horizontal_wrapped(|ui| {
                if widgets::action_button(
                    ui,
                    "Archive this record",
                    widgets::ActionStyle::Secondary,
                    state.archive_state_error.is_none(),
                )
                .clicked()
                {
                    state.archive_one(&transaction.transaction_id);
                }
                let _ = widgets::action_button(
                    ui,
                    "Keep in history",
                    widgets::ActionStyle::Quiet,
                    true,
                );
            });
        }

        if state.details_id.as_deref() == Some(transaction.transaction_id.as_str()) {
            ui.separator();
            show_transaction_details(ui, transaction, &reverify, clipboard);
        }
    });
}

fn show_archive_confirmation_dialog(ui: &mut egui::Ui, state: &mut RepairHistoryPageState) {
    let Some(ids) = state.archive_confirm.clone() else {
        return;
    };
    let mut open = true;
    let mut cancel_clicked = false;
    let mut archive_clicked = false;
    egui::Window::new("Archive stale records?")
        .collapsible(false)
        .resizable(false)
        .open(&mut open)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .show(ui.ctx(), |ui| {
            ui.label(
                egui::RichText::new(format!(
                    "{} old recovery record{} will be hidden from the active view",
                    ids.len(),
                    if ids.len() == 1 { "" } else { "s" }
                ))
                .strong(),
            );
            ui.add_space(6.0);
            ui.label(
                egui::RichText::new(
                    "This changes only EmuWiz's recovery-history visibility marker. Game files, \
                     transaction contents, and rollback/resume state will not be changed.",
                )
                .color(theme::muted(ui)),
            );
            ui.add_space(6.0);
            for id in &ids {
                ui.label(egui::RichText::new(id).monospace().small());
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Keep in history").clicked() {
                    cancel_clicked = true;
                }
                if ui
                    .add(egui::Button::new("Archive all stale records").fill(theme::danger(ui)))
                    .clicked()
                {
                    archive_clicked = true;
                }
            });
        });
    if cancel_clicked || !open {
        state.cancel_archive_confirmation();
    } else if archive_clicked {
        state.confirm_archive();
    }
}

/// The details panel for one transaction: every entry's full source and
/// destination path (wrapped, never truncated, each with its own Copy
/// button), final state, reverify result, and any recorded failure/recovery
/// evidence. Concise technical detail (generation, classifier version) is
/// collapsed rather than presented as the primary UI.
fn show_transaction_details(
    ui: &mut egui::Ui,
    transaction: &RenameTransaction,
    reverify: &[RepairReverifyEntry],
    clipboard: &mut dyn crate::ClipboardBackend,
) {
    for entry in &transaction.entries {
        ui.add_space(4.0);
        let tone = match entry.state {
            EntryState::Applied => widgets::StatusTone::Success,
            EntryState::RolledBack => widgets::StatusTone::Info,
            EntryState::Skipped => widgets::StatusTone::Pending,
            EntryState::ApplyFailed | EntryState::RollbackFailed => widgets::StatusTone::Blocked,
            EntryState::Planned | EntryState::PreflightPassed | EntryState::Applying => {
                widgets::StatusTone::Pending
            }
            EntryState::RollingBack => widgets::StatusTone::Warning,
        };
        widgets::status_badge(ui, entry.state.label(), tone);
        // Full paths, wrapped rather than truncated: this is the panel
        // where "which exact file" must be fully readable, with a Copy
        // button for pasting into a shell/file manager.
        detail_path_row(ui, clipboard, "Source", &entry.source_path);
        detail_path_row(ui, clipboard, "Destination", &entry.destination_path);
        if let Some(reverify_entry) = reverify
            .iter()
            .find(|candidate| candidate.source_path == entry.source_path)
        {
            let tone = match reverify_entry.outcome {
                RepairReverifyOutcome::Verified => widgets::StatusTone::Success,
                RepairReverifyOutcome::Missing | RepairReverifyOutcome::Changed => {
                    widgets::StatusTone::Blocked
                }
            };
            ui.horizontal(|ui| {
                ui.add_space(24.0);
                widgets::status_badge(
                    ui,
                    reverify_outcome_badge_label(reverify_entry.outcome),
                    tone,
                );
                ui.label(
                    egui::RichText::new(&reverify_entry.detail)
                        .small()
                        .color(theme::muted(ui)),
                );
            });
        }
        if let Some(reason) = &entry.failure_reason {
            ui.horizontal(|ui| {
                ui.add_space(24.0);
                ui.label(
                    egui::RichText::new(format!("Recovery/failure evidence: {reason}"))
                        .small()
                        .color(theme::muted(ui)),
                );
            });
        }
    }

    ui.collapsing("Technical details", |ui| {
        detail_label(
            ui,
            "Plan generation",
            &transaction.plan_generation.to_string(),
        );
        detail_label(
            ui,
            "Classifier version",
            transaction
                .classifier_version
                .as_deref()
                .unwrap_or("(none)"),
        );
        detail_label(ui, "Source scan root", &transaction.source_scan_root);
    });
}

/// One fully readable, copyable path row for the details panel: the label,
/// the whole path wrapped (never `.truncate()`d - this is the one place a
/// user needs to read the exact path without hovering), and a Copy button.
/// Deliberately not [`widgets::path_value`]/[`widgets::copyable_value`],
/// which truncate with hover text - the right shape for a compact summary
/// row, not for "source/destination must be fully readable" in Details.
fn detail_path_row(
    ui: &mut egui::Ui,
    clipboard: &mut dyn crate::ClipboardBackend,
    label: &str,
    path: &std::path::Path,
) {
    ui.horizontal_wrapped(|ui| {
        ui.add_space(24.0);
        ui.add_sized(
            [88.0, 0.0],
            egui::Label::new(egui::RichText::new(label).strong().small()),
        );
        let text = path.display().to_string();
        ui.add(egui::Label::new(egui::RichText::new(&text).monospace().small()).wrap());
        if widgets::action_button(ui, "Copy", widgets::ActionStyle::Quiet, true).clicked() {
            let _ = clipboard.set_text(text);
        }
    });
}

/// The "Undo" confirmation dialog. A no-op draw when nothing is pending.
/// Cancel is favoured: its button claims focus the first frame the dialog
/// appears, and closing the window (Esc/✕) is wired to Cancel, not Undo.
fn show_undo_confirmation_dialog(ui: &mut egui::Ui, state: &mut RepairHistoryPageState) {
    let Some(confirmation) = state.undo_confirm.clone() else {
        return;
    };
    let mut focus_cancel = state.undo_confirm_focus_cancel;
    let mut cancel_clicked = false;
    let mut undo_clicked = false;
    let mut open = true;

    egui::Window::new("Undo this repair?")
        .collapsible(false)
        .resizable(false)
        .open(&mut open)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .show(ui.ctx(), |ui| {
            ui.label(
                egui::RichText::new(format!(
                    "Transaction {} · {} applied change(s)",
                    confirmation.transaction_id, confirmation.applied_count
                ))
                .strong(),
            );
            ui.add_space(6.0);
            ui.label(
                egui::RichText::new(presentation::undo_confirmation_description(
                    state.transaction_by_id(&confirmation.transaction_id),
                ))
                .color(theme::muted(ui)),
            );
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let cancel = ui.add(egui::Button::new("Cancel"));
                if focus_cancel {
                    cancel.request_focus();
                    focus_cancel = false;
                }
                if cancel.clicked() {
                    cancel_clicked = true;
                }
                if ui
                    .add(egui::Button::new("Undo").fill(theme::danger(ui)))
                    .clicked()
                {
                    undo_clicked = true;
                }
            });
        });

    state.undo_confirm_focus_cancel = focus_cancel;
    if cancel_clicked || !open {
        state.cancel_undo_confirmation();
    } else if undo_clicked {
        state.confirm_undo();
    }
}

/// The "Clear completed history" confirmation dialog. A no-op draw when
/// nothing is pending. Names exactly which transactions will be removed -
/// the frozen ids from [`RepairHistoryPageState::open_clear_confirmation`] -
/// and states plainly what "safe to remove" means here, since "clear
/// history" could otherwise be misread as touching anything still
/// recoverable.
fn show_clear_confirmation_dialog(ui: &mut egui::Ui, state: &mut RepairHistoryPageState) {
    let Some(ids) = state.clear_confirm.clone() else {
        return;
    };
    let mut cancel_clicked = false;
    let mut clear_clicked = false;
    let mut open = true;

    egui::Window::new("Clear completed history?")
        .collapsible(false)
        .resizable(false)
        .open(&mut open)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .show(ui.ctx(), |ui| {
            ui.label(
                egui::RichText::new(format!(
                    "{} transaction{} will be removed from history",
                    ids.len(),
                    if ids.len() == 1 { "" } else { "s" }
                ))
                .strong(),
            );
            ui.add_space(6.0);
            ui.label(
                egui::RichText::new(
                    "Only transactions that were already rolled back, or that never actually \
                     changed anything on disk, are included. Nothing with an applied change \
                     still awaiting rollback, or left interrupted, is ever removed - this never \
                     touches ROM files themselves, only the history record.",
                )
                .color(theme::muted(ui)),
            );
            ui.add_space(6.0);
            egui::ScrollArea::vertical()
                .max_height(160.0)
                .min_scrolled_height(160.0)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    for id in &ids {
                        ui.label(egui::RichText::new(id).monospace().small());
                    }
                });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.add(egui::Button::new("Cancel")).clicked() {
                    cancel_clicked = true;
                }
                if ui
                    .add(egui::Button::new("Clear completed history").fill(theme::danger(ui)))
                    .clicked()
                {
                    clear_clicked = true;
                }
            });
        });

    if cancel_clicked || !open {
        state.cancel_clear_confirmation();
    } else if clear_clicked {
        state.confirm_clear();
    }
}

/// The last undo attempt's outcome, when there is one. Shown until
/// superseded by the next undo attempt or a manual refresh.
fn show_undo_result(ui: &mut egui::Ui, state: &RepairHistoryPageState) {
    if let Some(outcome) = &state.undo_outcome {
        ui.add_space(8.0);
        let (headline, tone) = match &outcome.result {
            RollbackResult::FullyRolledBack => ("Undo complete", widgets::StatusTone::Success),
            RollbackResult::PartiallyRolledBack { .. } => {
                ("Undo partially completed", widgets::StatusTone::Warning)
            }
            RollbackResult::RollbackFailed { .. } => ("Undo refused", widgets::StatusTone::Blocked),
        };
        widgets::card(ui, |ui| {
            ui.horizontal(|ui| {
                widgets::status_badge(ui, headline, tone);
                ui.label(egui::RichText::new(&outcome.transaction.transaction_id).monospace());
            });
            match &outcome.result {
                RollbackResult::FullyRolledBack => {
                    if archivefs_core::repair::optical_conversion::is_chd_conversion_output(
                        &outcome.transaction,
                    ) {
                        ui.label("Conversion undone. Original CUE/BIN files were verified at their reviewed paths.");
                    } else if archivefs_core::lossless_recompress::is_lossless_recompress_output(
                        &outcome.transaction,
                    ) {
                        ui.label("Conversion undone. The original was verified at its reviewed path before the compressed copy was removed.");
                    } else {
                        ui.label(format!(
                            "{} file(s) restored to their original path.",
                            outcome.transaction.rolled_back_count()
                        ));
                    }
                }
                RollbackResult::PartiallyRolledBack {
                    rolled_back,
                    failed,
                } => {
                    ui.label(format!(
                        "{} restored, {} not restored.",
                        rolled_back.len(),
                        failed.len()
                    ));
                    for (path, reason) in failed {
                        ui.label(
                            egui::RichText::new(format!("{}: {reason}", path.display()))
                                .small()
                                .color(theme::muted(ui)),
                        );
                    }
                }
                RollbackResult::RollbackFailed { failed } => {
                    for (path, reason) in failed {
                        ui.label(
                            egui::RichText::new(format!("{}: {reason}", path.display())).small(),
                        );
                    }
                }
            }
        });
    }
    if let Some(error) = &state.undo_error {
        ui.add_space(8.0);
        widgets::banner(ui, "Undo failed", error, widgets::StatusTone::Blocked);
    }
}

fn detail_label(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.horizontal_wrapped(|ui| {
        ui.add_sized(
            [140.0, 0.0],
            egui::Label::new(egui::RichText::new(label).strong()),
        );
        ui.add(egui::Label::new(value).wrap());
    });
}

#[cfg(test)]
mod tests;
