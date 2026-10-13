use super::super::restart::RequestedAction;
use super::*;
use crate::dat::rename_apply::compact_recovery::runtime::*;

fn reopened(n: usize) -> Rc<Bridge> {
    let b = fixture(n);
    b.apply(&b.load().unwrap()).unwrap();
    let ticket = b.store.ticket.clone();
    let bytes = b.base.original_bytes().to_vec();
    let prefix = b.prefix.borrow().clone();
    drop(b);
    trusted_fixture_restart(
        &ticket,
        Authority::decode_legacy(&bytes, usize::MAX).unwrap(),
        prefix,
    )
    .unwrap()
}
#[test]
fn selected_identity_approval_set_and_action_are_bound() {
    let b = reopened(2);
    let r = b.load().unwrap();
    let paths = r
        .transaction
        .entries
        .iter()
        .map(|e| e.source_path.to_string_lossy().into_owned())
        .collect();
    assert!(
        b.confirm_restart(
            "foreign",
            b.base.binding(),
            &r,
            &paths,
            RequestedAction::Undo
        )
        .is_err()
    );
    assert!(
        b.confirm_restart(
            b.base.transaction_id(),
            [0; 32],
            &r,
            &paths,
            RequestedAction::Undo
        )
        .is_err()
    );
    assert!(
        b.confirm_restart(
            b.base.transaction_id(),
            b.base.binding(),
            &r,
            &Default::default(),
            RequestedAction::Undo
        )
        .is_err()
    );
    assert!(
        b.confirm_restart(
            b.base.transaction_id(),
            b.base.binding(),
            &r,
            &paths,
            RequestedAction::Apply
        )
        .is_err()
    );
    assert!(b.undo(&r, &AtomicBool::new(false)).is_err());
    confirm_fixture(&b, RequestedAction::Undo).unwrap();
    let allocated = b.store.allocation().unwrap();
    let done = b.undo(&r, &AtomicBool::new(false)).unwrap();
    assert_eq!(
        done.result,
        crate::dat::rename_apply::model::RollbackResult::FullyRolledBack
    );
    restored(&done.transaction);
    assert!(
        b.undo(&b.load().unwrap(), &AtomicBool::new(false)).is_err(),
        "confirmation is single use"
    );
    assert_eq!(b.store.allocation().unwrap(), allocated);
}
#[test]
fn stale_filesystem_confirmation_refuses_before_any_checkpoint() {
    for change_source in [false, true] {
        let b = reopened(1);
        let r = b.load().unwrap();
        confirm_fixture(&b, RequestedAction::Undo).unwrap();
        let e = &r.transaction.entries[0];
        let changed = if change_source {
            &e.source_path
        } else {
            &e.destination_path
        };
        fs::write(changed, b"foreign changed bytes").unwrap();
        let evidence = fs::read(b.store.ticket.root.join(NAMESPACE).join(LEAF)).unwrap();
        assert!(b.undo(&r, &AtomicBool::new(false)).is_err());
        assert_eq!(fs::read(changed).unwrap(), b"foreign changed bytes");
        assert_eq!(
            fs::read(b.store.ticket.root.join(NAMESPACE).join(LEAF)).unwrap(),
            evidence
        );
        assert_eq!(b.runtime().state, RuntimeState::RecoveryBlocked);
    }
}
#[test]
fn changed_evidence_and_inherited_process_revoke_confirmation() {
    let b = reopened(1);
    let r = b.load().unwrap();
    confirm_fixture(&b, RequestedAction::Undo).unwrap();
    b.store
        .publish(&b.base, &[(0, Fact::UndoIntent)], &mut Real)
        .unwrap();
    assert!(b.undo(&r, &AtomicBool::new(false)).is_err());
    let now = b.load().unwrap();
    // Even supplying the fresh receipt cannot upgrade the old confirmation.
    assert!(b.undo(&now, &AtomicBool::new(false)).is_err());
    confirm_fixture(&b, RequestedAction::Undo).unwrap();
    b.confirmation.borrow_mut().as_mut().unwrap().process = std::process::id().wrapping_add(1);
    assert!(b.undo(&now, &AtomicBool::new(false)).is_err());
    assert!(!now.transaction.entries[0].source_path.exists());
}
#[test]
fn report_is_read_only_and_never_mistakes_partial_or_unknown_for_success() {
    let b = fixture(2);
    let base = &b.base;
    let mut bytes = Vec::new();
    let add = |bytes: &mut Vec<u8>, i, fact| {
        let previous = if bytes.is_empty() {
            [0; 32]
        } else {
            bytes[bytes.len() - 32..].try_into().unwrap()
        };
        bytes.extend(frame(base, i, fact, previous));
    };
    assert_eq!(
        project(base, &bytes, usize::MAX).state,
        RuntimeState::AwaitingApproval
    );
    add(&mut bytes, 0, Fact::ApplyIntent);
    assert_eq!(
        project(base, &bytes, usize::MAX).state,
        RuntimeState::PartiallyApplied
    );
    add(&mut bytes, 0, Fact::ApplyFailure);
    assert_eq!(
        project(base, &bytes, usize::MAX).state,
        RuntimeState::ApplyFailed
    );
    add(&mut bytes, 0, Fact::ApplyComplete);
    add(&mut bytes, 1, Fact::NoMutation);
    add(&mut bytes, 0, Fact::UndoIntent);
    assert_eq!(
        project(base, &bytes, usize::MAX).state,
        RuntimeState::UndoPartiallyCompleted
    );
    add(&mut bytes, 0, Fact::UndoComplete);
    assert_ne!(
        project(base, &bytes, usize::MAX).state,
        RuntimeState::FullyRolledBack
    );
    add(&mut bytes, u64::MAX, Fact::RollbackSeal);
    let done = project(base, &bytes, usize::MAX);
    assert_eq!(done.state, RuntimeState::FullyRolledBack);
    assert_eq!(done.next_action, NextAction::None);
    assert!(done.outstanding_operations.is_empty());
    bytes.push(1);
    assert_eq!(
        project(base, &bytes, usize::MAX).state,
        RuntimeState::EvidenceUnknownOrConflicting
    );
    assert_eq!(
        legacy(base.original_bytes(), usize::MAX).state,
        RuntimeState::LegacyMigrationRequired
    );
    assert_eq!(
        legacy(b"broken", usize::MAX).state,
        RuntimeState::EvidenceUnknownOrConflicting
    );
    let before = fs::read(b.store.ticket.root.join(NAMESPACE).join(LEAF)).unwrap();
    assert_eq!(b.runtime().state, RuntimeState::AwaitingApproval);
    assert_eq!(
        before,
        fs::read(b.store.ticket.root.join(NAMESPACE).join(LEAF)).unwrap()
    );
}
#[test]
fn applied_and_undo_available_are_separate_observations() {
    let b = reopened(1);
    let r = b.load().unwrap();
    let p = project(&b.base, &r.prefix, usize::MAX);
    assert_eq!(p.state, RuntimeState::Applied);
    assert_eq!(p.undo, UndoAvailability::RequiresFilesystemInspection);
    assert_eq!(
        b.runtime().undo,
        UndoAvailability::AvailableAfterConfirmation
    );
    assert!(
        b.undo(&r, &AtomicBool::new(false)).is_err(),
        "projection cannot authorize Undo"
    );
    let mut tx = b.base.transaction.clone();
    tx.entries[0].operation = TransactionOperation::CreateCopy {
        expected_source: tx.entries[0].source_path.clone(),
        destination_root: b.store.ticket.root.clone(),
    };
    let foreign = Authority::decode_legacy(&serde_json::to_vec(&tx).unwrap(), usize::MAX).unwrap();
    assert_eq!(
        project(&foreign, &[], usize::MAX).state,
        RuntimeState::UnsupportedOperation
    );
}

#[test]
fn fresh_apply_after_restart_requires_its_own_confirmation() {
    let b = fixture(1);
    let ticket = b.store.ticket.clone();
    let bytes = b.base.original_bytes().to_vec();
    drop(b);
    let b = trusted_fixture_restart(
        &ticket,
        Authority::decode_legacy(&bytes, usize::MAX).unwrap(),
        Vec::new(),
    )
    .unwrap();
    let r = b.load().unwrap();
    assert!(b.apply(&r).is_err());
    confirm_fixture(&b, RequestedAction::Undo).unwrap();
    assert!(b.apply(&r).is_err(), "Undo approval cannot authorize Apply");
    restored(&r.transaction);
    confirm_fixture(&b, RequestedAction::Apply).unwrap();
    b.apply(&r).unwrap();
    assert!(b.undo(&b.load().unwrap(), &AtomicBool::new(false)).is_err());
    confirm_fixture(&b, RequestedAction::Undo).unwrap();
    let undone = b.undo(&b.load().unwrap(), &AtomicBool::new(false)).unwrap();
    restored(&undone.transaction);
}

#[test]
fn rollback_seal_is_not_proof_of_current_filesystem_success() {
    let b = reopened(1);
    confirm_fixture(&b, RequestedAction::Undo).unwrap();
    let done = b.undo(&b.load().unwrap(), &AtomicBool::new(false)).unwrap();
    assert_eq!(b.runtime().state, RuntimeState::FullyRolledBack);
    fs::write(
        &done.transaction.entries[0].source_path,
        b"changed after completed rollback",
    )
    .unwrap();
    assert_eq!(b.runtime().state, RuntimeState::RecoveryBlocked);
    assert_eq!(b.runtime().next_action, NextAction::InspectEvidence);
    assert_eq!(b.runtime().undo, UndoAvailability::Blocked);
}
