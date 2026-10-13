use super::*;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

fn fixture(n: usize) -> Rc<Bridge> {
    let root = tempfile::Builder::new()
        .prefix("emuwiz-v2-e2e-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap()
        .keep();
    let mut entries = Vec::new();
    for i in 0..n {
        let source = root.join(format!("source-{i}-é.bin"));
        let destination = root.join(format!("destination-{i}-é.bin"));
        fs::write(&source, format!("synthetic original bytes {i}")).unwrap();
        entries.push(TransactionEntry {
            identity: crate::dat::rename_apply::identity::capture_identity(&source).unwrap(),
            original_basename: source.file_name().unwrap().to_str().unwrap().into(),
            proposed_basename: destination.file_name().unwrap().to_str().unwrap().into(),
            source_path: source,
            destination_path: destination,
            operation: TransactionOperation::RenameMove,
            preflight_passed: false,
            preflight_failures: vec![],
            state: EntryState::Planned,
            failure_reason: None,
            applied_at_unix: None,
            rolled_back_at_unix: None,
            unknown: BTreeMap::new(),
        });
    }
    let tx = RenameTransaction {
        transaction_id: "stage2b-synthetic".into(),
        plan_generation: 1,
        classifier_version: Some(crate::dat::classification::CLASSIFIER_VERSION.into()),
        created_at_unix: 1,
        source_scan_root: root.to_str().unwrap().into(),
        state: TransactionState::Planned,
        entries,
        created_directories: vec![],
        recovery_resolution: None,
        recovery_resolved_at_unix: None,
        unknown: BTreeMap::from([(
            "future_metadata".into(),
            serde_json::json!({"preserved":true}),
        )]),
    };
    let base = Authority::decode_legacy(&serde_json::to_vec(&tx).unwrap(), usize::MAX).unwrap();
    let b = Bridge::create(&root, base).unwrap();
    issuer_fixture::register(&b, serde_json::to_vec(&tx).unwrap());
    b
}
fn identity_and_states(a: &RenameTransaction, b: &RenameTransaction) {
    assert_eq!(a.transaction_id, b.transaction_id);
    assert_eq!(a.state, b.state);
    assert_eq!(a.unknown, b.unknown);
    assert_eq!(a.created_directories, b.created_directories);
    assert_eq!(a.entries.len(), b.entries.len());
    for (a, b) in a.entries.iter().zip(&b.entries) {
        assert_eq!(a.source_path, b.source_path);
        assert_eq!(a.destination_path, b.destination_path);
        assert_eq!(a.operation, b.operation);
        assert_eq!(a.identity, b.identity);
        assert_eq!(a.state, b.state);
    }
}
fn restored(tx: &RenameTransaction) {
    for (i, e) in tx.entries.iter().enumerate() {
        assert_eq!(
            fs::read(&e.source_path).unwrap(),
            format!("synthetic original bytes {i}").as_bytes()
        );
        assert!(!e.destination_path.exists());
        assert_eq!(
            crate::dat::rename_apply::identity::capture_identity(&e.source_path).unwrap(),
            e.identity
        );
    }
}
fn save_supervisor(b: &Bridge) {
    // Fixture supervisor evidence, not a production authentication mechanism.
    let r = &b.store.ticket.root;
    fs::write(r.join("supervisor-base"), b.base.original_bytes()).unwrap();
    fs::write(
        r.join("supervisor-ticket"),
        serde_json::to_vec(&b.store.ticket).unwrap(),
    )
    .unwrap();
    fs::write(r.join("supervisor-anchor"), &*b.prefix.borrow()).unwrap();
}
fn from_supervisor(root: &Path) -> io::Result<Rc<Bridge>> {
    let bytes = fs::read(root.join("supervisor-base"))?;
    let base = Authority::decode_legacy(&bytes, usize::MAX).map_err(protocol)?;
    let b = issuer_fixture::open(root, base)?;
    // This test helper simulates an explicit user decision, not journal loading.
    confirm_fixture(&b, RequestedAction::Undo)?;
    Ok(b)
}
fn child(root: &Path, mode: &str) -> std::process::Output {
    Command::new(std::env::current_exe().unwrap()).args(["--exact", "dat::rename_apply::compact_recovery::storage::integration::tests::fresh_process_driver", "--nocapture"])
        .env("EMUWIZ_SYNTHETIC_ISSUER_CONFIG",issuer_fixture::config_path(root).unwrap()).env("EMUWIZ_V2_E2E_ROOT",root).env("EMUWIZ_V2_E2E_MODE",mode).output().unwrap()
}
#[test]
fn fresh_process_driver() {
    let Some(root) = std::env::var_os("EMUWIZ_V2_E2E_ROOT") else {
        return;
    };
    let root = PathBuf::from(root);
    let mode = std::env::var("EMUWIZ_V2_E2E_MODE").unwrap();
    if mode == "locked" {
        assert!(from_supervisor(&root).is_err());
        return;
    }
    let b = from_supervisor(&root).unwrap();
    let fault = match mode.as_str() {
        "apply-intent" => Some((EntryState::Applying, 1, true)),
        "apply-moved" => Some((EntryState::Applied, 1, false)),
        "apply-complete" => Some((EntryState::Applied, 1, true)),
        "undo-intent" => Some((EntryState::RollingBack, 1, true)),
        "undo-moved" => Some((EntryState::RolledBack, 1, false)),
        "undo-complete" => Some((EntryState::RolledBack, 1, true)),
        _ => None,
    };
    *b.fault.borrow_mut() = fault;
    let receipt = b.load().unwrap();
    if mode.starts_with("apply") {
        confirm_fixture(&b, RequestedAction::Apply).unwrap();
        b.apply(&receipt).unwrap();
    } else {
        let result = b.undo(&receipt, &AtomicBool::new(false)).unwrap();
        assert_eq!(result.result, RollbackResult::FullyRolledBack);
        identity_and_states(&result.transaction, &b.load().unwrap().transaction);
        restored(&result.transaction);
        fs::write(
            root.join("final-receipt.json"),
            serde_json::to_vec(&result.transaction).unwrap(),
        )
        .unwrap();
    }
}
#[test]
fn real_executor_apply_undo_restart_and_bounded_growth() {
    for n in [1, 10, 50, 100] {
        let b = fixture(n);
        let original = b.base.original_bytes().to_vec();
        let blocks = b.store.allocation().unwrap();
        let applied = b.apply(&b.load().unwrap()).unwrap();
        identity_and_states(&applied.transaction, &b.load().unwrap().transaction);
        for (i, e) in applied.transaction.entries.iter().enumerate() {
            assert!(!e.source_path.exists());
            assert_eq!(
                fs::read(&e.destination_path).unwrap(),
                format!("synthetic original bytes {i}").as_bytes()
            );
        }
        let result = b.undo(&b.load().unwrap(), &AtomicBool::new(false)).unwrap();
        assert_eq!(result.result, RollbackResult::FullyRolledBack);
        identity_and_states(&result.transaction, &b.load().unwrap().transaction);
        restored(&result.transaction);
        let evidence = fs::read(b.store.ticket.root.join(NAMESPACE).join(LEAF)).unwrap();
        for _ in 0..4 {
            assert_eq!(
                b.undo(&b.load().unwrap(), &AtomicBool::new(false))
                    .unwrap()
                    .result,
                RollbackResult::FullyRolledBack
            );
        }
        assert_eq!(
            evidence,
            fs::read(b.store.ticket.root.join(NAMESPACE).join(LEAF)).unwrap()
        );
        assert_eq!(blocks, b.store.allocation().unwrap());
        assert_eq!(b.base.original_bytes(), original);
        let logical = budget(original.len() as u64, n as u64, 0, u64::MAX).unwrap();
        println!(
            "E2E_STORAGE n={n} base={} stage1_logical={} stage1_accounted={} allocated={} facts={} root={}",
            original.len(),
            logical.logical_bytes,
            logical.accounted_bytes,
            blocks,
            b.snapshot().unwrap().facts.len(),
            b.store.ticket.root.display()
        );
        save_supervisor(&b);
        let root = b.store.ticket.root.clone();
        drop(b);
        let out = child(&root, "recover");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
    }
}
#[test]
fn six_process_death_boundaries_recover_in_fresh_process() {
    for mode in [
        "apply-intent",
        "apply-moved",
        "apply-complete",
        "undo-intent",
        "undo-moved",
        "undo-complete",
    ] {
        let b = fixture(3);
        if mode.starts_with("undo") {
            b.apply(&b.load().unwrap()).unwrap();
        }
        save_supervisor(&b);
        let root = b.store.ticket.root.clone();
        let blocks = b.store.allocation().unwrap();
        drop(b);
        let out = child(&root, mode);
        assert_eq!(
            out.status.code(),
            Some(73),
            "{mode}: {} {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        if mode == "undo-intent" {
            let leaf = root.join(NAMESPACE).join(LEAF);
            let bytes = fs::read(&leaf).unwrap();
            for _ in 0..3 {
                assert_eq!(child(&root, mode).status.code(), Some(73));
                assert_eq!(fs::read(&leaf).unwrap(), bytes);
            }
        }
        let b = from_supervisor(&root).unwrap();
        let interrupted = b.load().unwrap();
        assert_ne!(interrupted.transaction.state, TransactionState::RolledBack);
        let e = &interrupted.transaction.entries[1];
        if mode == "apply-intent" {
            assert!(e.source_path.exists());
            assert!(!e.destination_path.exists());
        }
        if mode == "apply-moved" {
            assert!(!e.source_path.exists());
            assert!(e.destination_path.exists());
            assert_eq!(e.state, EntryState::Applying);
        }
        if mode == "undo-moved" {
            assert!(e.source_path.exists());
            assert!(!e.destination_path.exists());
            assert_eq!(e.state, EntryState::RollingBack);
        }
        save_supervisor(&b);
        drop(b);
        let out = child(&root, "recover");
        assert!(
            out.status.success(),
            "{mode}: {} {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let b = from_supervisor(&root).unwrap();
        restored(&b.load().unwrap().transaction);
        assert_eq!(blocks, b.store.allocation().unwrap());
        let out = child(&root, "locked");
        assert!(out.status.success());
        println!("CRASH_RECOVERY {mode} PASS root={}", root.display());
    }
}
#[test]
fn stale_foreign_conflicting_and_inherited_receipts_refuse_before_mutation() {
    let mut b = fixture(2);
    let old = b.load().unwrap();
    b.apply(&old).unwrap();
    let good = b.load().unwrap();
    let before = fs::read(b.store.ticket.root.join(NAMESPACE).join(LEAF)).unwrap();
    assert!(b.undo(&old, &AtomicBool::new(false)).is_err());
    let mut foreign = good.clone();
    foreign.transaction.entries[0].source_path = b.store.ticket.root.join("foreign");
    assert!(b.undo(&foreign, &AtomicBool::new(false)).is_err());
    foreign = good.clone();
    foreign
        .transaction
        .created_directories
        .push(b.store.ticket.root.join("foreign-dir"));
    assert!(b.undo(&foreign, &AtomicBool::new(false)).is_err());
    save_supervisor(&b);
    assert!(child(&b.store.ticket.root, "locked").status.success());
    let pid = b.store.process;
    Rc::get_mut(&mut b).unwrap().store.process = pid.wrapping_add(1);
    assert!(b.undo(&good, &AtomicBool::new(false)).is_err());
    Rc::get_mut(&mut b).unwrap().store.process = pid;
    assert_eq!(
        before,
        fs::read(b.store.ticket.root.join(NAMESPACE).join(LEAF)).unwrap()
    );
    // A valid but truncated committed prefix is also refused against a held
    // supervisor anchor, not accepted merely because its hashes are valid.
    let slot = slot(&b.base, 1, Fact::ApplyComplete).unwrap();
    b.store
        .file
        .write_all_at(
            &vec![0; SLOT as usize],
            b.store.layout.base_end + slot * SLOT,
        )
        .unwrap();
    b.store.file.sync_all().unwrap();
    assert!(b.undo(&good, &AtomicBool::new(false)).is_err());
    for e in &good.transaction.entries {
        assert!(!e.source_path.exists());
        assert!(e.destination_path.exists());
    }
}
#[test]
fn partial_undo_preserves_modified_output_and_never_claims_completion() {
    let b = fixture(3);
    b.apply(&b.load().unwrap()).unwrap();
    let receipt = b.load().unwrap();
    let changed = &receipt.transaction.entries[1].destination_path;
    fs::write(changed, b"user modified synthetic output").unwrap();
    let outcome = b.undo(&receipt, &AtomicBool::new(false)).unwrap();
    assert_ne!(outcome.result, RollbackResult::FullyRolledBack);
    identity_and_states(&outcome.transaction, &b.load().unwrap().transaction);
    assert_eq!(
        fs::read(changed).unwrap(),
        b"user modified synthetic output"
    );
    assert_eq!(
        b.load().unwrap().transaction.entries[2].state,
        EntryState::RolledBack
    );
    let retry = b.undo(&b.load().unwrap(), &AtomicBool::new(false)).unwrap();
    assert_ne!(retry.result, RollbackResult::FullyRolledBack);
    assert_eq!(
        fs::read(changed).unwrap(),
        b"user modified synthetic output"
    );
}
#[test]
fn legacy_detection_is_read_only_and_cannot_activate_adapter() {
    for n in [75, 100] {
        let b = super::super::tests::base(n, 300000);
        let original = b.original_bytes().to_vec();
        let root = super::super::tests::root();
        let path = root.join("legacy.json");
        fs::write(&path, &original).unwrap();
        let before = fs::metadata(&path).unwrap();
        let decoded = Authority::decode_legacy(&fs::read(&path).unwrap(), 1024 * 1024).unwrap();
        assert_eq!(decoded.transaction.entries.len(), n);
        assert!(Bridge::create(&root, decoded).is_err());
        assert!(!root.join(NAMESPACE).exists());
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(fs::metadata(&path).unwrap().ino(), before.ino());
    }
}

#[test]
fn outside_fixture_and_corrupt_record_cannot_reach_mutation() {
    let b = fixture(1);
    let mut tx = b.base.transaction.clone();
    let root = super::super::tests::root();
    tx.source_scan_root = root.to_string_lossy().into_owned();
    // Real files exist, but belong to a different fixture's authority.
    let base = Authority::decode_legacy(&serde_json::to_vec(&tx).unwrap(), usize::MAX).unwrap();
    assert!(Bridge::create(&root, base).is_err());
    assert!(!root.join(NAMESPACE).exists());
    restored(&tx);
    b.apply(&b.load().unwrap()).unwrap();
    let receipt = b.load().unwrap();
    b.store
        .file
        .write_all_at(&[0xff], b.store.layout.base_end)
        .unwrap();
    b.store.file.sync_all().unwrap();
    assert!(b.undo(&receipt, &AtomicBool::new(false)).is_err());
    let e = &receipt.transaction.entries[0];
    assert!(!e.source_path.exists());
    assert_eq!(
        fs::read(&e.destination_path).unwrap(),
        b"synthetic original bytes 0"
    );
}

#[path = "stage2c_tests.rs"]
mod stage2c;

#[test]
fn restart_without_confirmation_cannot_undo() {
    let b = fixture(1);
    b.apply(&b.load().unwrap()).unwrap();
    let ticket = b.store.ticket.clone();
    let bytes = b.base.original_bytes().to_vec();
    let prefix = b.prefix.borrow().clone();
    drop(b);
    let b = trusted_fixture_restart(
        &ticket,
        Authority::decode_legacy(&bytes, usize::MAX).unwrap(),
        prefix,
    )
    .unwrap();
    let receipt = b.load().unwrap();
    let journal = fs::read(ticket.root.join(NAMESPACE).join(LEAF)).unwrap();
    assert!(
        b.undo(&receipt, &AtomicBool::new(false)).is_err(),
        "restart requires renewed confirmation"
    );
    assert_eq!(
        fs::read(ticket.root.join(NAMESPACE).join(LEAF)).unwrap(),
        journal
    );
    assert!(!receipt.transaction.entries[0].source_path.exists());
    assert_eq!(
        fs::read(&receipt.transaction.entries[0].destination_path).unwrap(),
        b"synthetic original bytes 0"
    );
}

// Explicit synthetic UI confirmation. Real callers must obtain the selected
// id/digest and approval set independently; fixture files are not authentication.
fn confirm_fixture(b: &Bridge, action: RequestedAction) -> io::Result<()> {
    let grant = issuer_fixture::grant(b, action)?;
    b.accept_approval(&grant, action)
}
fn trusted_fixture_restart(
    ticket: &Ticket,
    base: Authority,
    _old_prefix: Vec<u8>,
) -> io::Result<Rc<Bridge>> {
    issuer_fixture::open(&ticket.root, base)
}
#[path = "durable_tests.rs"]
mod durable;
#[path = "issuer_fixture.rs"]
mod issuer_fixture;
#[path = "restart_tests.rs"]
mod restart_tests;

#[test]
fn empty_caller_prefix_is_not_a_trusted_restart_context() {
    let b = fixture(1);
    let ticket = b.store.ticket.clone();
    let bytes = b.base.original_bytes().to_vec();
    drop(b);
    assert!(
        Bridge::reopen(
            &ticket,
            Authority::decode_legacy(&bytes, usize::MAX).unwrap(),
            Vec::new()
        )
        .is_err()
    );
}

#[path = "protected_service.rs"]
mod protected_service;

#[path = "legacy_tests.rs"]
mod legacy_tests;
