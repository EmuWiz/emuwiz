//! Disposable offline fixture controller. No production migration authority.
use super::super::legacy;
use super::*;
use crate::dat::rename_apply::{journal, journal_store};

struct Fixture {
    root: PathBuf,
    journals: PathBuf,
    approved: RenameTransaction,
    evidence: legacy::Evidence,
}
impl Fixture {
    fn create(n: usize, historical: bool) -> Self {
        let parent = tempfile::Builder::new()
            .prefix("emuwiz-legacy-continuation-")
            .permissions(fs::Permissions::from_mode(0o700))
            // Keep the historical fixture path comparable to the original
            // reproduction. Deep TMP paths multiply old full-snapshot storage;
            // those genuinely over-budget variants must still refuse.
            .tempdir_in("/tmp")
            .unwrap()
            .keep();
        let root = parent.join("roms");
        let journals = parent.join("journals");
        if historical {
            // Preserved, inspected producer: no background tasks in its Apply
            // path. This freshly created private fixture has no pre-existing
            // old writers. This does not establish exclusion for real journals.
            let producer = std::env::var_os("EMUWIZ_LEGACY_APPLIER")
                .expect("preserved legacy Apply driver required");
            let output = Command::new(producer)
                .args(["apply", parent.to_str().unwrap(), &n.to_string()])
                .env_remove("LD_PRELOAD")
                .env_remove("R2S_FORCE_ID")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        } else {
            fs::create_dir(&root).unwrap();
            fs::create_dir(&journals).unwrap();
            let mut entries = Vec::new();
            for i in 0..n {
                let source = root.join(format!("item{i}.original.hdf"));
                let destination = root.join(format!("item{i} canonical.hdf"));
                fs::write(&source, format!("bytes of item{i}")).unwrap();
                let identity =
                    crate::dat::rename_apply::identity::capture_identity(&source).unwrap();
                fs::rename(&source, &destination).unwrap(); // synthetic legacy fixture setup only
                entries.push(TransactionEntry {
                    original_basename: source.file_name().unwrap().to_str().unwrap().into(),
                    proposed_basename: destination.file_name().unwrap().to_str().unwrap().into(),
                    source_path: source,
                    destination_path: destination,
                    identity,
                    operation: TransactionOperation::RenameMove,
                    preflight_passed: true,
                    preflight_failures: vec![],
                    state: EntryState::Applied,
                    failure_reason: None,
                    applied_at_unix: Some(1),
                    rolled_back_at_unix: None,
                    unknown: BTreeMap::new(),
                });
            }
            let tx = RenameTransaction {
                transaction_id: "legacy-synthetic".into(),
                plan_generation: 1,
                classifier_version: None,
                created_at_unix: 1,
                source_scan_root: root.to_str().unwrap().into(),
                state: TransactionState::Applied,
                entries,
                created_directories: vec![],
                recovery_resolution: None,
                recovery_resolved_at_unix: None,
                unknown: BTreeMap::from([
                    (
                        "_emuwiz_journal_receipt".into(),
                        serde_json::json!({"owner":"fixture-owner","revision":1}),
                    ),
                    (
                        "future_metadata".into(),
                        serde_json::json!({"retained":true}),
                    ),
                ]),
            };
            fs::write(
                journal::journal_path(&journals, &tx.transaction_id).unwrap(),
                serde_json::to_vec(&tx).unwrap(),
            )
            .unwrap();
        }
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        let (mut txs, problems) = journal::list_journals(&journals);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(txs.len(), 1);
        let approved = txs.remove(0);
        // Independent controller's exact known fixture plan and known original
        // bytes are checked before granting any authority. Journal alone is not approval.
        assert_eq!(approved.entries.len(), n);
        for (i, e) in approved.entries.iter().enumerate() {
            assert_eq!(e.source_path, root.join(format!("item{i}.original.hdf")));
            assert_eq!(
                e.destination_path,
                root.join(format!("item{i} canonical.hdf"))
            );
            assert_eq!(
                fs::read(&e.destination_path).unwrap(),
                format!("bytes of item{i}").as_bytes()
            );
        }
        let evidence = legacy::Evidence::capture(&journals).unwrap();
        Self {
            root,
            journals,
            approved,
            evidence,
        }
    }
    fn begin(&self) -> Rc<Bridge> {
        let b = legacy::prepare(&self.root, &self.evidence, &self.approved).unwrap();
        issuer_fixture::register(&b, b.base.original_bytes().to_vec());
        b
    }
    fn ready(&self) -> Rc<Bridge> {
        let b = self.begin();
        assert_eq!(b.load().unwrap().transaction, self.approved);
        b
    }
    fn restored(&self) {
        for (i, e) in self.approved.entries.iter().enumerate() {
            assert_eq!(
                fs::read(&e.source_path).unwrap(),
                format!("bytes of item{i}").as_bytes()
            );
            assert!(!e.destination_path.exists());
            assert_eq!(
                crate::dat::rename_apply::identity::capture_identity(&e.source_path).unwrap(),
                e.identity
            );
        }
        self.evidence.unchanged().unwrap();
    }
}
fn undo(b: &Rc<Bridge>) {
    confirm_fixture(b, RequestedAction::Undo).unwrap();
    let outcome = b.undo(&b.load().unwrap(), &AtomicBool::new(false)).unwrap();
    assert_eq!(outcome.result, RollbackResult::FullyRolledBack);
    assert_eq!(outcome.transaction.state, TransactionState::RolledBack);
    assert!(
        outcome
            .transaction
            .entries
            .iter()
            .all(|e| e.state == EntryState::RolledBack)
    );
    identity_and_states(&outcome.transaction, &b.load().unwrap().transaction);
}
#[test]
fn legacy_continuation_requires_approval_and_preserves_all_original_evidence() {
    let f = Fixture::create(10, false);
    let b = f.ready();
    assert!(b.undo(&b.load().unwrap(), &AtomicBool::new(false)).is_err());
    assert!(confirm_fixture(&b, RequestedAction::Apply).is_err());
    let allocation = b.store.allocation().unwrap();
    undo(&b);
    f.restored();
    let image = fs::read(f.root.join(NAMESPACE).join(LEAF)).unwrap();
    for _ in 0..3 {
        undo(&b);
    }
    assert_eq!(image, fs::read(f.root.join(NAMESPACE).join(LEAF)).unwrap());
    assert_eq!(allocation, b.store.allocation().unwrap());
}
#[test]
fn legacy_capacity_refusal_is_before_allocation_and_retry_uses_reserved_container() {
    let f = Fixture::create(3, false);
    journal_store::with_test_free_bytes(0, || {
        assert!(legacy::prepare(&f.root, &f.evidence, &f.approved).is_err());
    });
    assert!(!f.root.join(NAMESPACE).exists());
    f.evidence.unchanged().unwrap();
    let b = f.ready();
    let allocation = b.store.allocation().unwrap();
    journal_store::with_test_free_bytes(0, || undo(&b));
    assert_eq!(allocation, b.store.allocation().unwrap());
    f.restored();
    // Existing cap and overflow refusal are unchanged, with no sparse-file bypass.
    assert!(journal_store::compact_legacy_budget(&f.journals, u64::MAX, 1).is_err());
    assert!(
        journal_store::compact_legacy_budget(&f.journals, journal_store::compact_legacy_limit(), 1)
            .is_err()
    );
}
#[test]
fn legacy_foreign_receipt_missing_identity_and_changed_evidence_are_refused() {
    let f = Fixture::create(2, false);
    let mut foreign = f.approved.clone();
    foreign.entries[0].destination_path = f.root.join("foreign");
    assert!(legacy::prepare(&f.root, &f.evidence, &foreign).is_err());
    let mut missing = f.approved.clone();
    missing.entries[0].identity.freshness = None;
    let base =
        Authority::decode_legacy(&serde_json::to_vec(&missing).unwrap(), usize::MAX).unwrap();
    assert!(legacy::supported(&base).is_err());
    fs::write(&f.approved.entries[0].destination_path, b"foreign bytes").unwrap();
    assert!(legacy::prepare(&f.root, &f.evidence, &f.approved).is_err());
    assert!(!f.root.join(NAMESPACE).exists());
    fs::write(f.journals.join("unexpected"), b"evidence").unwrap();
    assert!(f.evidence.unchanged().is_err());
}
struct Short;
impl Io for Short {
    fn write(&mut self, f: &File, offset: u64, bytes: &[u8]) -> io::Result<()> {
        f.write_all_at(&bytes[..3.min(bytes.len())], offset)?;
        f.sync_all()?;
        Err(io::Error::from_raw_os_error(libc::ENOSPC))
    }
}
#[test]
fn legacy_interrupted_import_is_not_apply_authority_and_exact_retry_is_bounded() {
    let f = Fixture::create(3, false);
    let bytes =
        fs::read(journal::journal_path(&f.journals, &f.approved.transaction_id).unwrap()).unwrap();
    let base = Authority::decode_legacy(&bytes, usize::MAX).unwrap();
    let store = Store::reserve(&f.root, &base, CAP, &mut Real).unwrap();
    let allocation = store.allocation().unwrap();
    let ticket = store.ticket.clone();
    assert!(store.publish_base(&base, &mut Short).is_err());
    assert!(store.scan(&base).is_err());
    f.evidence.unchanged().unwrap();
    drop(store);
    let store = Store::reopen(&ticket, &base, CAP).unwrap();
    assert!(store.scan(&base).is_err());
    store.publish_base(&base, &mut Real).unwrap();
    store.publish_base(&base, &mut Real).unwrap();
    let scan = store.scan(&base).unwrap();
    assert!(scan.stream.is_empty());
    assert_eq!(
        materialize(&base, &scan.stream, usize::MAX)
            .unwrap()
            .entries,
        vec![ObservedEntry::Applied; 3]
    );
    assert_eq!(allocation, store.allocation().unwrap());
    f.evidence.unchanged().unwrap();
}

fn worker(root: &Path, mode: &str) -> std::process::Output {
    Command::new(std::env::current_exe().unwrap())
        .args(["--exact","dat::rename_apply::compact_recovery::storage::integration::tests::legacy_tests::legacy_restart_worker","--nocapture"])
        .env("EMUWIZ_LEGACY_ROOT",root).env("EMUWIZ_LEGACY_MODE",mode)
        .env("EMUWIZ_SYNTHETIC_ISSUER_CONFIG",issuer_fixture::config_path(root).unwrap())
        .output().unwrap()
}
#[test]
fn legacy_restart_worker() {
    let Some(root) = std::env::var_os("EMUWIZ_LEGACY_ROOT") else {
        return;
    };
    let root = PathBuf::from(root);
    let original = fs::read(root.join("controller-base")).unwrap();
    let base = Authority::decode_legacy(&original, usize::MAX).unwrap();
    let mode = std::env::var("EMUWIZ_LEGACY_MODE").unwrap();
    let b = issuer_fixture::open(&root, base);
    if mode == "locked" {
        assert!(b.is_err());
        return;
    }
    let b = b.unwrap();
    if mode == "die" {
        *b.fault.borrow_mut() = Some((EntryState::RolledBack, 1, false));
    }
    undo(&b);
}
#[test]
fn legacy_partial_undo_death_restart_and_competing_process() {
    let f = Fixture::create(5, false);
    let b = f.ready();
    fs::write(f.root.join("controller-base"), b.base.original_bytes()).unwrap();
    let allocation = b.store.allocation().unwrap();
    assert!(worker(&f.root, "locked").status.success());
    drop(b);
    assert_eq!(worker(&f.root, "die").status.code(), Some(73));
    assert!(f.approved.entries.iter().any(|e| e.source_path.exists()));
    assert!(
        f.approved
            .entries
            .iter()
            .any(|e| e.destination_path.exists())
    );
    f.evidence.unchanged().unwrap();
    let result = worker(&f.root, "finish");
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    f.restored();
    let base = Authority::decode_legacy(
        &fs::read(f.root.join("controller-base")).unwrap(),
        usize::MAX,
    )
    .unwrap();
    let b = issuer_fixture::open(&f.root, base).unwrap();
    assert_eq!(
        b.load().unwrap().transaction.state,
        TransactionState::RolledBack
    );
    assert_eq!(allocation, b.store.allocation().unwrap());
}
#[test]
#[ignore = "requires preserved pre-capacity publisher; synthetic private fixtures only"]
fn legacy_original_75_and_100_entry_regressions() {
    for n in [75, 100] {
        let f = Fixture::create(n, true);
        let mut receipt = f.approved.clone();
        let failure = rollback::rollback_transaction_confined(
            &mut receipt,
            &f.journals,
            &AtomicBool::new(false),
            &TrustedRoots::from_paths([&f.root]),
        );
        assert!(failure.is_err());
        f.evidence.unchanged().unwrap();
        let b = f.ready();
        let allocated = b.store.allocation().unwrap();
        let original = b.base.original_bytes().to_vec();
        undo(&b);
        f.restored();
        assert_eq!(original, b.base.original_bytes());
        assert_eq!(allocated, b.store.allocation().unwrap());
        println!(
            "LEGACY_RECOVERED n={n} old_charge={} base={} compact_allocated={allocated} root={}",
            f.evidence.charge,
            original.len(),
            f.root.display()
        );
    }
}

#[test]
fn legacy_partial_undo_enospc_keeps_evidence_and_restarts() {
    let f = Fixture::create(3, false);
    let b = f.ready();
    let original = b.base.original_bytes().to_vec();
    let allocated = b.store.allocation().unwrap();
    *b.publication_fault.borrow_mut() =
        Some((Fact::UndoComplete, recovery::PublicationFault::Short(3)));
    confirm_fixture(&b, RequestedAction::Undo).unwrap();
    let result = b.undo(&b.load().unwrap(), &AtomicBool::new(false));
    assert!(
        result
            .as_ref()
            .map_or(true, |o| o.result != RollbackResult::FullyRolledBack)
    );
    assert!(
        b.load().is_err(),
        "torn evidence is not successful rollback"
    );
    f.evidence.unchanged().unwrap();
    assert!(f.approved.entries.iter().any(|e| e.source_path.exists()));
    drop(b);
    let base = Authority::decode_legacy(&original, usize::MAX).unwrap();
    let b = issuer_fixture::open(&f.root, base).unwrap();
    undo(&b);
    f.restored();
    assert_eq!(allocated, b.store.allocation().unwrap());
}

#[test]
fn legacy_symlink_and_unsupported_operations_cannot_be_imported() {
    let f = Fixture::create(1, false);
    let mut unsupported = f.approved.clone();
    unsupported.entries[0].operation = TransactionOperation::CreateCopy {
        expected_source: unsupported.entries[0].source_path.clone(),
        destination_root: f.root.clone(),
    };
    let base =
        Authority::decode_legacy(&serde_json::to_vec(&unsupported).unwrap(), usize::MAX).unwrap();
    assert!(legacy::supported(&base).is_err());
    let link = f.journals.join("foreign-link");
    std::os::unix::fs::symlink(&f.approved.entries[0].destination_path, &link).unwrap();
    assert!(legacy::Evidence::capture(&f.journals).is_err());
    assert!(legacy::prepare(&f.root, &f.evidence, &f.approved).is_err());
    assert!(!f.root.join(NAMESPACE).exists());
}

#[test]
fn legacy_retained_evidence_exhaustion_refuses_without_deleting_or_mutating() {
    let f = Fixture::create(1, false);
    // A sparse retained diagnostic is charged by logical size, not just blocks.
    // It must not bypass admission, and no earlier evidence may be reclaimed.
    let diagnostic = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(f.journals.join("retained-diagnostic"))
        .unwrap();
    diagnostic
        .set_len(journal_store::compact_legacy_limit() - f.evidence.charge - 64 * 1024)
        .unwrap();
    diagnostic.sync_all().unwrap();
    let evidence = legacy::Evidence::capture(&f.journals).unwrap();
    let error = legacy::prepare(&f.root, &evidence, &f.approved)
        .err()
        .unwrap();
    assert!(error.to_string().contains("journal capacity"), "{error}");
    assert!(!f.root.join(NAMESPACE).exists());
    evidence.unchanged().unwrap();
    assert!(!f.approved.entries[0].source_path.exists());
    assert_eq!(
        fs::read(&f.approved.entries[0].destination_path).unwrap(),
        b"bytes of item0"
    );
}
