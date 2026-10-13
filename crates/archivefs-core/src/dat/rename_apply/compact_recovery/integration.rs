//! Test-only adapter, not a production recovery entry point. The supervisor
//! supplies an out-of-band identity ticket and a trusted committed prefix.
//! Serialized records alone never grant permission to call the executor.
use super::*;
use crate::dat::rename_apply::{executor, model::*, preflight::DirectoryPolicy, rollback};
use crate::safe_read::TrustedRoots;
use std::cell::{Cell, RefCell};
#[path = "integration_recovery.rs"]
mod recovery;
use recovery::PublicationFault;
mod approval;
mod legacy;
mod restart;
use restart::{Confirmation, RequestedAction};
use std::rc::Rc;
use std::sync::atomic::AtomicBool;

const CAP: u64 = 64 * 1024 * 1024;
thread_local! { static ACTIVE: RefCell<Option<Rc<Bridge>>> = const { RefCell::new(None) }; }

pub(crate) fn checkpoint(dir: &Path, tx: &mut RenameTransaction) -> Option<io::Result<()>> {
    ACTIVE.with(|active| active.borrow().clone().map(|b| b.checkpoint(dir, tx)))
}
pub(crate) fn storage_installed() -> bool {
    ACTIVE.with(|active| active.borrow().is_some())
}
struct Installed;
impl Drop for Installed {
    fn drop(&mut self) {
        ACTIVE.with(|a| {
            a.borrow_mut().take();
        });
    }
}
#[derive(Clone)]
struct Receipt {
    transaction: RenameTransaction,
    prefix: Vec<u8>,
}
struct Bridge {
    restarted: bool,
    issuer: RefCell<Option<approval::Verifier>>,
    confirmation: RefCell<Option<Confirmation>>,
    base: Authority,
    store: Store,
    // In this experiment the supervisor retains this anchor independently.
    // A production restart trust root remains an activation prerequisite.
    prefix: RefCell<Vec<u8>>,
    fault: RefCell<Option<(EntryState, usize, bool)>>,
    checkpoint_count: Cell<usize>,
    checkpoint_fault: RefCell<Option<(usize, bool)>>,
    publication_fault: RefCell<Option<(Fact, PublicationFault)>>,
}
impl Bridge {
    fn create(root: &Path, base: Authority) -> io::Result<Rc<Self>> {
        Self::supported(&base)?;
        Self::confined(root, &base)?;
        Self::allocate(root, base, false)
    }
    fn allocate(root: &Path, base: Authority, restarted: bool) -> io::Result<Rc<Self>> {
        let store = Store::reserve(root, &base, CAP, &mut Real)?;
        store.publish_base(&base, &mut Real)?;
        Ok(Rc::new(Self {
            restarted,
            issuer: RefCell::new(None),
            confirmation: RefCell::new(None),
            base,
            store,
            prefix: RefCell::new(Vec::new()),
            fault: RefCell::new(None),
            checkpoint_count: Cell::new(0),
            checkpoint_fault: RefCell::new(None),
            publication_fault: RefCell::new(None),
        }))
    }
    fn reopen(_ticket: &Ticket, _base: Authority, _prefix: Vec<u8>) -> io::Result<Rc<Self>> {
        Err(fail(
            "caller prefixes, empty or otherwise, are not trusted recovery context",
        ))
    }
    fn reopen_trusted(
        trusted: &approval::Verifier,
        context: &approval::Context,
        base: Authority,
    ) -> io::Result<Rc<Self>> {
        let ticket = context.ticket(trusted)?;
        if base.transaction.state == TransactionState::Applied {
            legacy::supported(&base)?;
        } else {
            Self::supported(&base)?;
        }
        Self::confined(&ticket.root, &base)?;
        let store = Store::reopen(&ticket, &base, CAP)?;
        context.check(trusted, &store, &base)?;
        let prefix = store.scan(&base)?.stream;
        context.check(trusted, &store, &base)?;
        Ok(Rc::new(Self {
            restarted: true,
            issuer: RefCell::new(Some(trusted.clone())),
            confirmation: RefCell::new(None),
            base,
            store,
            prefix: RefCell::new(prefix),
            fault: RefCell::new(None),
            checkpoint_count: Cell::new(0),
            checkpoint_fault: RefCell::new(None),
            publication_fault: RefCell::new(None),
        }))
    }
    fn supported(base: &Authority) -> io::Result<()> {
        let tx = &base.transaction;
        if tx.state != TransactionState::Planned
            || tx.entries.is_empty()
            || !tx.created_directories.is_empty()
            || tx.recovery_resolution.is_some()
            || crate::dat::rename_apply::exact_resume::has_envelope(tx)
            || tx.entries.iter().any(|e| {
                e.state != EntryState::Planned
                    || e.operation != TransactionOperation::RenameMove
                    || e.identity.kind != ObjectKind::RegularFile
            })
        {
            return Err(fail(
                "synthetic adapter supports new regular-file RenameMove only; legacy inspection grants no authority",
            ));
        }
        Ok(())
    }
    fn confined(root: &Path, base: &Authority) -> io::Result<()> {
        if base.transaction.source_scan_root != root.to_string_lossy()
            || base.transaction.entries.iter().any(|e| {
                e.source_path.parent() != Some(root)
                    || e.destination_path.parent() != Some(root)
                    || e.source_path == e.destination_path
                    || e.identity.freshness.is_none()
            })
        {
            return Err(fail(
                "operation outside private synthetic root or missing reviewed identity",
            ));
        }
        Ok(())
    }
    fn snapshot(&self) -> io::Result<Snapshot> {
        self.store.bound()?;
        let s = self.store.scan(&self.base)?;
        if s.pending.is_some() {
            return Err(fail(
                "incomplete checkpoint: exact publication retry required",
            ));
        }
        if !s.stream.starts_with(&self.prefix.borrow()) {
            return Err(fail(
                "committed evidence lost or replaced since trusted checkpoint",
            ));
        }
        *self.prefix.borrow_mut() = s.stream.clone();
        Ok(s)
    }
    fn load(&self) -> io::Result<Receipt> {
        let s = self.snapshot()?;
        let obs = materialize(&self.base, &s.stream, usize::MAX).map_err(protocol)?;
        let mut tx = self.base.transaction.clone();
        for (i, (e, state)) in tx.entries.iter_mut().zip(obs.entries).enumerate() {
            e.state = match state {
                ObservedEntry::Pending => EntryState::Planned,
                // Failure does not prove whether rename occurred. Preserve
                // the core reconciler's in-flight state until identity checks
                // establish Applied or Skipped; never bypass reconciliation.
                ObservedEntry::ApplyUnresolved => EntryState::Applying,
                ObservedEntry::Applied => EntryState::Applied,
                ObservedEntry::UndoUnresolved => {
                    if s.facts.contains_key(&(i as u64, Fact::UndoFailure as u8)) {
                        EntryState::RollbackFailed
                    } else {
                        EntryState::RollingBack
                    }
                }
                ObservedEntry::Undone => EntryState::RolledBack,
                ObservedEntry::Unchanged => EntryState::Skipped,
            };
            // The finite format does not pretend to preserve per-attempt time
            // or arbitrary diagnostic text. Immutable original metadata stays.
            if matches!(
                e.state,
                EntryState::ApplyFailed | EntryState::RollbackFailed
            ) || (e.state == EntryState::Applying
                && s.facts.contains_key(&(i as u64, Fact::ApplyFailure as u8)))
            {
                e.failure_reason =
                    Some("recorded operation failure; explicit inspection required".into());
            }
        }
        tx.state = if obs.rollback_recorded {
            TransactionState::RolledBack
        } else if tx
            .entries
            .iter()
            .any(|e| e.state == EntryState::RollbackFailed)
        {
            TransactionState::RollbackFailed
        } else if tx
            .entries
            .iter()
            .any(|e| matches!(e.state, EntryState::RollingBack | EntryState::RolledBack))
        {
            TransactionState::RollingBack
        } else if obs.cancelled
            || tx
                .entries
                .iter()
                .any(|e| e.state == EntryState::ApplyFailed)
        {
            TransactionState::ApplyFailed
        } else if tx
            .entries
            .iter()
            .all(|e| matches!(e.state, EntryState::Applied | EntryState::Skipped))
        {
            if tx.entries.iter().any(|e| e.state == EntryState::Applied) {
                TransactionState::Applied
            } else {
                TransactionState::ApplyFailed
            }
        } else if tx
            .entries
            .iter()
            .any(|e| matches!(e.state, EntryState::Applying | EntryState::Applied))
        {
            TransactionState::Applying
        } else {
            TransactionState::Planned
        };
        Ok(Receipt {
            transaction: tx,
            prefix: s.stream,
        })
    }
    fn verify(&self, receipt: &Receipt) -> io::Result<()> {
        let now = self.load()?;
        if receipt.prefix != now.prefix || receipt.transaction != now.transaction {
            return Err(fail(
                "foreign or stale complete receipt refused before mutation",
            ));
        }
        Ok(())
    }
    fn installed(self: &Rc<Self>) -> io::Result<Installed> {
        ACTIVE.with(|a| {
            if a.borrow().is_some() {
                return Err(fail("nested synthetic backend refused"));
            }
            *a.borrow_mut() = Some(self.clone());
            Ok(Installed)
        })
    }
    fn apply(self: &Rc<Self>, receipt: &Receipt) -> io::Result<executor::ApplyOutcome> {
        let _lease = self.consume_confirmation(receipt, RequestedAction::Apply)?;
        self.verify(receipt)?;
        if receipt.transaction.state != TransactionState::Planned || !receipt.prefix.is_empty() {
            return Err(fail("only fresh explicitly approved Apply is supported"));
        }
        let _installed = self.installed()?;
        let mut tx = receipt.transaction.clone();
        let approved_paths = tx
            .entries
            .iter()
            .map(|e| e.source_path.to_string_lossy().into_owned())
            .collect();
        let generation = tx.plan_generation;
        executor::apply_transaction(&mut executor::ApplyExecution {
            transaction: &mut tx,
            approved_paths,
            current_generation: generation,
            trusted: TrustedRoots::from_paths([&self.store.ticket.root]),
            journal_dir: self.store.ticket.root.clone(),
            hard_conflict_mode: executor::HardConflictMode::AbortAll,
            cancel: &AtomicBool::new(false),
            directory_policy: DirectoryPolicy::SameDirectory,
            allow_symlink_source: false,
        })
        .map_err(fail)
    }
    fn undo(
        self: &Rc<Self>,
        receipt: &Receipt,
        cancel: &AtomicBool,
    ) -> io::Result<rollback::RollbackOutcome> {
        let _lease = self.consume_confirmation(receipt, RequestedAction::Undo)?;
        self.verify(receipt)?; // Must precede the core's already-rolled-back fast path.
        let _installed = self.installed()?;
        let mut tx = receipt.transaction.clone();
        rollback::rollback_transaction_confined(
            &mut tx,
            &self.store.ticket.root,
            cancel,
            &TrustedRoots::from_paths([&self.store.ticket.root]),
        )
        .map_err(fail)
    }
    fn checkpoint(&self, dir: &Path, tx: &mut RenameTransaction) -> io::Result<()> {
        if dir != self.store.ticket.root {
            return Err(fail("foreign journal directory"));
        }
        // Compare every authority-bearing field; only runtime observations may
        // change. In particular unknown fields and created directories remain bound.
        let mut fixed = tx.clone();
        fixed.state = self.base.transaction.state;
        for (e, original) in fixed.entries.iter_mut().zip(&self.base.transaction.entries) {
            e.state = original.state;
            e.preflight_passed = original.preflight_passed;
            e.preflight_failures = original.preflight_failures.clone();
            e.failure_reason = original.failure_reason.clone();
            e.applied_at_unix = original.applied_at_unix;
            e.rolled_back_at_unix = original.rolled_back_at_unix;
        }
        if fixed != self.base.transaction {
            return Err(fail("immutable operation authority changed"));
        }
        self.checkpoint_edge(false);
        let fault = *self.fault.borrow();
        let trigger = fault.is_some_and(|(state, index, _)| tx.entries[index].state == state);
        if trigger && !fault.unwrap().2 {
            unsafe { libc::_exit(73) }
        }
        let s = self.snapshot()?;
        let obs = materialize(&self.base, &s.stream, usize::MAX).map_err(protocol)?;
        let mut facts = Vec::new();
        for (i, (e, old)) in tx.entries.iter().zip(&obs.entries).enumerate() {
            let index = i as u64;
            let fact = match (old, e.state) {
                (ObservedEntry::Pending, EntryState::Applying) => Some(Fact::ApplyIntent),
                (ObservedEntry::ApplyUnresolved, EntryState::Applied) => Some(Fact::ApplyComplete),
                (ObservedEntry::Pending | ObservedEntry::ApplyUnresolved, EntryState::Skipped) => {
                    Some(Fact::NoMutation)
                }
                (ObservedEntry::Applied, EntryState::RollingBack) => Some(Fact::UndoIntent),
                (ObservedEntry::UndoUnresolved, EntryState::RolledBack) => Some(Fact::UndoComplete),
                (ObservedEntry::ApplyUnresolved, EntryState::ApplyFailed) => {
                    Some(Fact::ApplyFailure)
                }
                (ObservedEntry::UndoUnresolved, EntryState::RollbackFailed) => {
                    Some(Fact::UndoFailure)
                }
                // Reconciliation may observe that a durable undo intent did
                // not execute. Keep that intent, reusing core retry semantics.
                (ObservedEntry::UndoUnresolved, EntryState::Applied | EntryState::RollingBack) => {
                    None
                }
                (ObservedEntry::Pending, EntryState::Planned | EntryState::PreflightPassed)
                | (ObservedEntry::ApplyUnresolved, EntryState::Applying)
                | (ObservedEntry::Applied, EntryState::Applied)
                | (ObservedEntry::Undone, EntryState::RolledBack)
                | (ObservedEntry::Unchanged, EntryState::Skipped) => None,
                _ => {
                    return Err(fail(format!(
                        "unrepresentable checkpoint {old:?} -> {:?}",
                        e.state
                    )));
                }
            };
            if let Some(f) = fact {
                if !s.facts.contains_key(&(index, f as u8)) {
                    facts.push((index, f));
                }
            }
        }
        if tx.state == TransactionState::ApplyFailed && !obs.cancelled {
            facts.push((u64::MAX, Fact::Cancel));
        }
        if tx.state == TransactionState::RolledBack && !obs.rollback_recorded {
            for (i, e) in tx.entries.iter_mut().enumerate() {
                if matches!(e.state, EntryState::Planned | EntryState::PreflightPassed) {
                    facts.push((i as u64, Fact::NoMutation));
                    e.state = EntryState::Skipped;
                }
            }
            facts.push((u64::MAX, Fact::RollbackSeal));
        }
        self.publish_checkpoint(&facts)?;
        self.snapshot()?;
        self.checkpoint_edge(true);
        if trigger && fault.unwrap().2 {
            unsafe { libc::_exit(73) }
        }
        Ok(())
    }
}

#[path = "integration_tests.rs"]
mod tests;
