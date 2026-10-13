use super::*;
struct Interrupted(usize);
impl Io for Interrupted {
    fn write(&mut self, file: &File, offset: u64, bytes: &[u8]) -> io::Result<()> {
        file.write_all_at(&bytes[..self.0.min(bytes.len())], offset)?;
        file.sync_all()?;
        Err(io::Error::from_raw_os_error(libc::ENOSPC))
    }
}
#[test]
fn interrupted_intent_restarts_and_undoes_without_growth() {
    let b = fixture(1);
    let blocks = b.store.allocation().unwrap();
    assert!(
        b.store
            .publish(&b.base, &[(0, Fact::ApplyIntent)], &mut Interrupted(75))
            .is_err()
    );
    save_supervisor(&b);
    let root = b.store.ticket.root.clone();
    drop(b);
    let b = from_supervisor(&root).expect("exact interrupted intent should be recoverable");
    let outcome = b.undo(&b.load().unwrap(), &AtomicBool::new(false)).unwrap();
    assert_eq!(outcome.result, RollbackResult::FullyRolledBack);
    restored(&outcome.transaction);
    assert_eq!(b.store.allocation().unwrap(), blocks);
}

fn run(root: &Path, mode: &str) -> std::process::Output {
    Command::new(std::env::current_exe().unwrap()).args(["--exact",
        "dat::rename_apply::compact_recovery::storage::integration::tests::stage2c::checkpoint_child", "--nocapture"])
        .env("EMUWIZ_SYNTHETIC_ISSUER_CONFIG",issuer_fixture::config_path(root).unwrap()).env("EMUWIZ_V2_STAGE2C_ROOT",root).env("EMUWIZ_V2_STAGE2C_MODE",mode).output().unwrap()
}
#[test]
fn checkpoint_child() {
    let Some(root) = std::env::var_os("EMUWIZ_V2_STAGE2C_ROOT") else {
        return;
    };
    let root = PathBuf::from(root);
    let mode = std::env::var("EMUWIZ_V2_STAGE2C_MODE").unwrap();
    let b = from_supervisor(&root).unwrap();
    let args: Vec<_> = mode.split(':').collect();
    if args[0] == "apply" || args[0] == "failed-apply" {
        confirm_fixture(&b, RequestedAction::Apply).unwrap();
    }
    if args[0] == "refuse" {
        let result = b.undo(&b.load().unwrap(), &AtomicBool::new(false)).unwrap();
        assert_ne!(result.result, RollbackResult::FullyRolledBack);
        assert!(!result.transaction.is_fully_rolled_back());
        let e = &result.transaction.entries[0];
        assert!(!e.source_path.exists());
        assert_eq!(
            fs::read(&e.destination_path).unwrap(),
            b"foreign boundary fixture"
        );
        fs::write(
            root.join("stage2c-partial.json"),
            serde_json::to_vec(&result.transaction).unwrap(),
        )
        .unwrap();
        return;
    }
    if args[0] == "recover" {
        let receipt = b.load().unwrap();
        // Recovered evidence cannot turn a spent transaction into fresh Apply.
        if !receipt.prefix.is_empty() {
            assert!(b.apply(&receipt).is_err());
            // Failed execution attempts spend the handoff too. Explicitly renew
            // the fixture controller's Undo decision after the negative probe.
            confirm_fixture(&b, RequestedAction::Undo).unwrap();
        }
        let outcome = b.undo(&receipt, &AtomicBool::new(false)).unwrap();
        assert_eq!(outcome.result, RollbackResult::FullyRolledBack);
        identity_and_states(&outcome.transaction, &b.load().unwrap().transaction);
        restored(&outcome.transaction);
        fs::write(
            root.join("stage2c-final.json"),
            serde_json::to_vec(&outcome.transaction).unwrap(),
        )
        .unwrap();
        return;
    }
    if args[1] == "checkpoint" {
        *b.checkpoint_fault.borrow_mut() = Some((args[2].parse().unwrap(), args[3] == "after"));
    } else {
        let fact = Fact::from_tag(args[2].parse().unwrap()).unwrap();
        let fault = if args[1] == "short" {
            PublicationFault::Short(args[3].parse().unwrap())
        } else {
            PublicationFault::Exit(match args[3] {
                "write" => Event::RecordWrite,
                "sync" => Event::RecordSync,
                "commit" => Event::RecordCommit,
                "commit-sync" => Event::RecordCommitSync,
                _ => panic!(),
            })
        };
        *b.publication_fault.borrow_mut() = Some((fact, fault));
    }
    if args[0] == "failed-apply" {
        crate::dat::rename_apply::executor::set_test_before_rename_hook(Some(|source| {
            let destination =
                source.with_file_name(source.file_name().unwrap().to_str().unwrap().replacen(
                    "source-",
                    "destination-",
                    1,
                ));
            fs::write(destination, b"foreign boundary fixture").unwrap();
        }));
    }
    let receipt = b.load().unwrap();
    let result = if args[0] == "apply" || args[0] == "failed-apply" {
        b.apply(&receipt).map(|_| ())
    } else {
        b.undo(&receipt, &AtomicBool::new(false)).map(|_| ())
    };
    assert!(result.is_err(), "fault did not trigger: {mode}");
    unsafe { libc::_exit(78) }
}
fn prepare(phase: &str) -> (PathBuf, u64) {
    let b = fixture(1);
    if phase == "undo" {
        b.apply(&b.load().unwrap()).unwrap();
    }
    if phase == "skip" {
        b.store
            .publish(&b.base, &[(0, Fact::ApplyIntent)], &mut Real)
            .unwrap();
        b.load().unwrap();
    }
    save_supervisor(&b);
    (b.store.ticket.root.clone(), b.store.allocation().unwrap())
}
fn recover_and_verify(root: &Path, blocks: u64, label: &str) {
    let before = fs::read(root.join(NAMESPACE).join(LEAF)).unwrap();
    let out = run(root, "recover");
    assert!(
        out.status.success(),
        "{label}: {} {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let b = from_supervisor(root).unwrap();
    restored(&b.load().unwrap().transaction);
    assert_eq!(b.store.allocation().unwrap(), blocks);
    // Prior committed slot bytes remain identical. Pending capacity may finish;
    // no previously committed block may change during repair or recovery.
    let after = fs::read(root.join(NAMESPACE).join(LEAF)).unwrap();
    assert_eq!(
        &before[..b.store.layout.base_end as usize],
        &after[..b.store.layout.base_end as usize]
    );
    for (old, new) in before[b.store.layout.base_end as usize..]
        .chunks_exact(SLOT as usize)
        .zip(after[b.store.layout.base_end as usize..].chunks_exact(SLOT as usize))
    {
        if old[FRAME_BYTES * 2] == COMMITTED {
            assert_eq!(old, new);
        }
    }
    drop(b);
    for _ in 0..2 {
        assert!(run(root, "recover").status.success());
    }
    assert_eq!(after, fs::read(root.join(NAMESPACE).join(LEAF)).unwrap());
    println!(
        "STAGE2C_CASE {label} allocated={blocks} root={}",
        root.display()
    );
}
#[test]
fn every_apply_undo_checkpoint_before_and_after_process_death() {
    for (phase, count) in [("apply", 5), ("undo", 4)] {
        for index in 1..=count {
            for edge in ["before", "after"] {
                let (root, blocks) = prepare(phase);
                let mode = format!("{phase}:checkpoint:{index}:{edge}");
                let out = run(&root, &mode);
                assert_eq!(
                    out.status.code(),
                    Some(76),
                    "{mode}: {}",
                    String::from_utf8_lossy(&out.stdout)
                );
                recover_and_verify(&root, blocks, &mode);
            }
        }
    }
}
#[test]
fn every_fact_publication_boundary_and_short_write_recovers() {
    for (phase, fact) in [
        ("apply", Fact::ApplyIntent),
        ("apply", Fact::ApplyComplete),
        ("undo", Fact::UndoIntent),
        ("undo", Fact::UndoComplete),
        ("undo", Fact::RollbackSeal),
        ("skip", Fact::NoMutation),
    ] {
        for edge in ["write", "sync", "commit", "commit-sync"] {
            let (root, blocks) = prepare(phase);
            let mode = format!("{phase}:event:{}:{edge}", fact as u8);
            let out = run(&root, &mode);
            assert_eq!(
                out.status.code(),
                Some(77),
                "{mode}: {}",
                String::from_utf8_lossy(&out.stdout)
            );
            recover_and_verify(&root, blocks, &mode);
        }
        for cut in [0, 1, 75, 221, 222] {
            let (root, blocks) = prepare(phase);
            let mode = format!("{phase}:short:{}:{cut}", fact as u8);
            let out = run(&root, &mode);
            assert_eq!(
                out.status.code(),
                Some(78),
                "{mode}: {}",
                String::from_utf8_lossy(&out.stdout)
            );
            recover_and_verify(&root, blocks, &mode);
        }
    }
}
#[test]
fn repair_retries_are_bounded_and_conflicts_preserved() {
    let b = fixture(1);
    assert!(
        b.store
            .publish(&b.base, &[(0, Fact::ApplyIntent)], &mut Interrupted(75))
            .is_err()
    );
    save_supervisor(&b);
    let root = b.store.ticket.root.clone();
    let raw = b.base.original_bytes().to_vec();
    let before = fs::read(root.join(NAMESPACE).join(LEAF)).unwrap();
    let blocks = b.store.allocation().unwrap();
    drop(b);
    for _ in 0..10 {
        let base = Authority::decode_legacy(&raw, usize::MAX).unwrap();
        let b = issuer_fixture::open(&root, base).unwrap();
        let grant = issuer_fixture::grant(&b, RequestedAction::Undo).unwrap();
        assert!(
            b.accept_approval_with(
                &grant,
                RequestedAction::Undo,
                &mut Interrupted(0),
                || Ok(())
            )
            .is_err()
        );
        assert_eq!(before, fs::read(root.join(NAMESPACE).join(LEAF)).unwrap());
    }
    recover_and_verify(&root, blocks, "repeated-repair-enospc");
    let b = fixture(1);
    assert!(
        b.store
            .publish(&b.base, &[(0, Fact::ApplyIntent)], &mut Interrupted(75))
            .is_err()
    );
    let byte = b.store.read(b.store.layout.base_end + 12, 1).unwrap()[0];
    b.store
        .file
        .write_all_at(
            &[if byte == 16 { 1 } else { 16 }],
            b.store.layout.base_end + 12,
        )
        .unwrap();
    b.store.file.sync_all().unwrap();
    save_supervisor(&b);
    let root = b.store.ticket.root.clone();
    let before = fs::read(root.join(NAMESPACE).join(LEAF)).unwrap();
    drop(b);
    assert!(from_supervisor(&root).is_err());
    assert_eq!(before, fs::read(root.join(NAMESPACE).join(LEAF)).unwrap());
}
#[test]
fn pending_success_requires_original_filesystem_identity() {
    let (root, _) = prepare("apply");
    assert_eq!(run(&root, "apply:short:2:75").status.code(), Some(78));
    let base: RenameTransaction =
        serde_json::from_slice(&fs::read(root.join("supervisor-base")).unwrap()).unwrap();
    let dest = &base.entries[0].destination_path;
    fs::write(dest, b"foreign bytes").unwrap();
    let before = fs::read(root.join(NAMESPACE).join(LEAF)).unwrap();
    assert!(from_supervisor(&root).is_err());
    assert_eq!(before, fs::read(root.join(NAMESPACE).join(LEAF)).unwrap());
    assert_eq!(fs::read(dest).unwrap(), b"foreign bytes");
    assert!(!base.entries[0].source_path.exists());
}
#[test]
fn restart_cannot_expand_operation_or_approval_authority() {
    let b = fixture(1);
    b.apply(&b.load().unwrap()).unwrap();
    save_supervisor(&b);
    let root = b.store.ticket.root.clone();
    let ticket = b.store.ticket.clone();
    let original = b.base.original_bytes().to_vec();
    drop(b);
    let b = from_supervisor(&root).unwrap();
    let receipt = b.load().unwrap();
    assert!(b.apply(&receipt).is_err());
    let mut forged = receipt.clone();
    forged.transaction.entries[0].operation = TransactionOperation::ReplaceExisting {
        original_identity: forged.transaction.entries[0].identity.clone(),
        destination_root: root.clone(),
    };
    assert!(b.undo(&forged, &AtomicBool::new(false)).is_err());
    forged = receipt.clone();
    forged.transaction.transaction_id = "foreign".into();
    assert!(b.undo(&forged, &AtomicBool::new(false)).is_err());
    drop(b);
    let mut foreign: RenameTransaction = serde_json::from_slice(&original).unwrap();
    foreign.transaction_id = "foreign".into();
    let base =
        Authority::decode_legacy(&serde_json::to_vec(&foreign).unwrap(), usize::MAX).unwrap();
    assert!(issuer_fixture::open(&ticket.root, base).is_err());
    let b = from_supervisor(&root).unwrap();
    let destination = &receipt.transaction.entries[0].destination_path;
    fs::write(destination, b"changed after restart").unwrap();
    // Explicitly review the changed observation; the core must still refuse
    // to restore foreign bytes. Separate tests assert stale approval refusal.
    confirm_fixture(&b, RequestedAction::Undo).unwrap();
    let outcome = b.undo(&b.load().unwrap(), &AtomicBool::new(false)).unwrap();
    assert_ne!(outcome.result, RollbackResult::FullyRolledBack);
    assert_eq!(fs::read(destination).unwrap(), b"changed after restart");
}
#[test]
fn every_other_operation_family_is_refused_before_storage_creation() {
    let b = fixture(1);
    let e = &b.base.transaction.entries[0];
    let root = &b.store.ticket.root;
    for operation in [
        TransactionOperation::ReplaceExisting {
            original_identity: e.identity.clone(),
            destination_root: root.clone(),
        },
        TransactionOperation::CreateSymlink {
            expected_target: e.source_path.clone(),
            destination_root: root.clone(),
        },
        TransactionOperation::CreateHardlink {
            expected_source: e.source_path.clone(),
            destination_root: root.clone(),
        },
        TransactionOperation::CreateCopy {
            expected_source: e.source_path.clone(),
            destination_root: root.clone(),
        },
    ] {
        let fresh = super::super::super::tests::root();
        let mut tx = b.base.transaction.clone();
        tx.entries[0].operation = operation;
        let base = Authority::decode_legacy(&serde_json::to_vec(&tx).unwrap(), usize::MAX).unwrap();
        assert!(
            Bridge::create(&fresh, base)
                .err()
                .unwrap()
                .to_string()
                .contains("RenameMove only")
        );
        assert!(!fresh.join(NAMESPACE).exists());
        restored(&tx);
    }
}

#[test]
fn failed_apply_evidence_is_reconciled_before_undo() {
    for moved in [false, true] {
        let b = fixture(1);
        b.store
            .publish(&b.base, &[(0, Fact::ApplyIntent)], &mut Real)
            .unwrap();
        if moved {
            crate::dat::rename_apply::executor::apply_mutation(&b.base.transaction.entries[0])
                .unwrap();
        }
        b.store
            .publish(&b.base, &[(0, Fact::ApplyFailure)], &mut Real)
            .unwrap();
        save_supervisor(&b);
        let root = b.store.ticket.root.clone();
        let blocks = b.store.allocation().unwrap();
        drop(b);
        recover_and_verify(
            &root,
            blocks,
            if moved {
                "apply-failure-moved"
            } else {
                "apply-failure-unmoved"
            },
        );
    }
}

#[test]
fn inherited_repair_refuses_before_creating_operation_lease() {
    let mut b = fixture(1);
    let before: std::collections::BTreeSet<_> = fs::read_dir(&b.store.ticket.root)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    let process = b.store.process;
    Rc::get_mut(&mut b).unwrap().store.process = process.wrapping_add(1);
    assert!(b.repair_pending(&mut Real).is_err());
    Rc::get_mut(&mut b).unwrap().store.process = process;
    let after: std::collections::BTreeSet<_> = fs::read_dir(&b.store.ticket.root)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(before, after);
    restored(&b.base.transaction);
}

#[test]
fn failure_and_cancellation_fact_interruptions_never_claim_success() {
    for (phase, fact) in [
        ("failed-apply", Fact::ApplyFailure),
        ("failed-apply", Fact::Cancel),
        ("bad-undo", Fact::UndoFailure),
    ] {
        for (kind, edge, expected) in [
            ("event", "write", 77),
            ("event", "sync", 77),
            ("event", "commit", 77),
            ("event", "commit-sync", 77),
            ("short", "0", 78),
            ("short", "1", 78),
            ("short", "75", 78),
            ("short", "221", 78),
            ("short", "222", 78),
        ] {
            let (root, blocks) = prepare(if phase == "bad-undo" { "undo" } else { "apply" });
            let raw: RenameTransaction =
                serde_json::from_slice(&fs::read(root.join("supervisor-base")).unwrap()).unwrap();
            let destination = &raw.entries[0].destination_path;
            if phase == "bad-undo" {
                fs::write(destination, b"foreign boundary fixture").unwrap();
            }
            let mode = format!("{phase}:{kind}:{}:{edge}", fact as u8);
            let out = run(&root, &mode);
            assert_eq!(
                out.status.code(),
                Some(expected),
                "{mode}: {} {}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(fs::read(destination).unwrap(), b"foreign boundary fixture");
            if phase == "failed-apply" {
                // The harness-created conflict is retained beside the fixture;
                // EmuWiz never removes it or mistakes it for transaction output.
                fs::rename(destination, root.join("retained-foreign-conflict")).unwrap();
                recover_and_verify(&root, blocks, &mode);
                assert_eq!(
                    fs::read(root.join("retained-foreign-conflict")).unwrap(),
                    b"foreign boundary fixture"
                );
            } else {
                for _ in 0..3 {
                    let out = run(&root, "refuse");
                    assert!(
                        out.status.success(),
                        "{mode}: {} {}",
                        String::from_utf8_lossy(&out.stdout),
                        String::from_utf8_lossy(&out.stderr)
                    );
                }
                let b = from_supervisor(&root).unwrap();
                assert_eq!(b.store.allocation().unwrap(), blocks);
                assert!(!b.store.observe(&b.base).unwrap().rollback_recorded);
                println!(
                    "STAGE2C_REFUSAL {mode} allocated={blocks} root={}",
                    root.display()
                );
            }
        }
    }
}
