//! Synthetic confirmation boundary. These values cannot be deserialized.
//! Reuses the executor's approved-source set and exact-resume operation model;
//! this is a freshness seal around caller approval, not a new operation policy.
use super::*;
use crate::dat::rename_apply::identity::capture_identity;
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RequestedAction {
    Apply,
    Undo,
}

pub(super) struct Confirmation {
    pub(super) process: u32,
    action: RequestedAction,
    receipt: Receipt,
    observations: Vec<(Option<ObjectIdentity>, Option<ObjectIdentity>)>,
}

impl Bridge {
    fn observations(&self) -> io::Result<Vec<(Option<ObjectIdentity>, Option<ObjectIdentity>)>> {
        self.store.bound()?;
        let capture = |p: &Path| match capture_identity(p) {
            Ok(i) => Ok(Some(i)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        };
        let values = self
            .base
            .transaction
            .entries
            .iter()
            .map(|e| Ok((capture(&e.source_path)?, capture(&e.destination_path)?)))
            .collect::<io::Result<Vec<_>>>()?;
        self.store.bound()?;
        Ok(values)
    }

    /// Explicit caller confirmation, NEVER called by reopen/load/materialize.
    /// selected_id and digest must come from the independently trusted selection,
    /// not be copied automatically from the journal being inspected. The fixture
    /// supervisor plays the user; production UI/authentication is not enabled.
    pub(super) fn confirm_restart(
        &self,
        selected_id: &str,
        digest: [u8; 32],
        receipt: &Receipt,
        approved_paths: &BTreeSet<String>,
        action: RequestedAction,
    ) -> io::Result<()> {
        // A failed replacement confirmation revokes the earlier one too.
        self.confirmation.borrow_mut().take();
        self.verify(receipt)?;
        if selected_id != self.base.transaction_id() || digest != self.base.binding() {
            return Err(fail(
                "selected transaction or immutable authority digest differs",
            ));
        }
        let operations: Vec<ExactResumeOperation> = self
            .base
            .transaction
            .entries
            .iter()
            .enumerate()
            .map(|(index, e)| ExactResumeOperation {
                index,
                source_path: e.source_path.clone(),
                destination_path: e.destination_path.clone(),
                operation: e.operation.clone(),
                identity: e.identity.clone(),
                original_basename: e.original_basename.clone(),
                proposed_basename: e.proposed_basename.clone(),
            })
            .collect();
        let expected: BTreeSet<String> = operations
            .iter()
            .map(|e| e.source_path.to_string_lossy().into_owned())
            .collect();
        if expected.len() != operations.len() || &expected != approved_paths {
            return Err(fail(
                "exact approved operation set differs; renewed review required",
            ));
        }
        if action == RequestedAction::Apply
            && (!receipt.prefix.is_empty()
                || receipt.transaction.state != TransactionState::Planned)
        {
            return Err(fail(
                "restart cannot resume Apply; only a fresh approved transaction is eligible",
            ));
        }
        let observations = self.observations()?;
        self.verify(receipt)?;
        *self.confirmation.borrow_mut() = Some(Confirmation {
            process: std::process::id(),
            action,
            receipt: receipt.clone(),
            observations,
        });
        Ok(())
    }

    pub(super) fn consume_confirmation(
        &self,
        receipt: &Receipt,
        action: RequestedAction,
    ) -> io::Result<()> {
        self.store.bound()?;
        if !self.restarted {
            return Ok(());
        }
        let approval = self
            .confirmation
            .borrow_mut()
            .take()
            .ok_or_else(|| fail("restart requires explicit transaction-bound confirmation"))?;
        if approval.process != std::process::id()
            || approval.action != action
            || approval.receipt.transaction != receipt.transaction
            || approval.receipt.prefix != receipt.prefix
            || approval.observations != self.observations()?
        {
            return Err(fail(
                "restart confirmation is stale or belongs to another action/process; review again",
            ));
        }
        self.verify(receipt)
    }
}

impl Bridge {
    pub(super) fn runtime(&self) -> runtime::RuntimeReport {
        use crate::dat::rename_apply::reconcile::{RecoveryIssueKind, classify_entry};
        use runtime::*;
        let Ok(snapshot) = self.snapshot() else {
            return RuntimeReport::blocked(RuntimeState::EvidenceUnknownOrConflicting);
        };
        let mut report = project(&self.base, &snapshot.stream, usize::MAX);
        if matches!(
            report.state,
            RuntimeState::EvidenceUnknownOrConflicting
                | RuntimeState::UnsupportedOperation
                | RuntimeState::LegacyMigrationRequired
                | RuntimeState::RecoveryBlocked
        ) {
            return report;
        }
        let Ok(receipt) = self.load() else {
            return RuntimeReport::blocked(RuntimeState::RecoveryBlocked);
        };
        for (i, e) in receipt.transaction.entries.iter().enumerate() {
            let kind = classify_entry(e, i).kind;
            let valid = match e.state {
                EntryState::Applied => kind == RecoveryIssueKind::RenameConfirmed,
                EntryState::Planned | EntryState::Skipped | EntryState::RolledBack => {
                    kind == RecoveryIssueKind::RenameDidNotHappen
                }
                EntryState::Applying | EntryState::RollingBack => matches!(
                    kind,
                    RecoveryIssueKind::RenameConfirmed | RecoveryIssueKind::RenameDidNotHappen
                ),
                _ => false,
            };
            if !valid {
                return RuntimeReport::blocked(RuntimeState::RecoveryBlocked);
            }
        }
        if self.store.bound().is_err() {
            return RuntimeReport::blocked(RuntimeState::RecoveryBlocked);
        }
        if report.undo == UndoAvailability::RequiresFilesystemInspection {
            report.undo = UndoAvailability::AvailableAfterConfirmation;
        }
        report
    }
}
