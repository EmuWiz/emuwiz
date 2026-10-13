//! Private real-file fixtures; syscall-stage ENOSPC injection is thread local.
use super::*;
use crate::atomic_text::{Event, tests::install_hook};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

fn batch(root: &Path, count: usize) -> (RenameTransaction, PathBuf) {
    let names: Vec<_> = (0..count).map(|i| format!("rom{i:03}.bin")).collect();
    apply_many(root, &names.iter().map(String::as_str).collect::<Vec<_>>())
}
fn restored(tx: &RenameTransaction) {
    for entry in &tx.entries {
        assert_eq!(
            std::fs::read(&entry.source_path).unwrap(),
            b"fixture contents"
        );
        assert!(!entry.destination_path.exists());
    }
}

#[test]
fn legacy_50_75_100_apply_undo_keeps_large_metadata_without_snapshot_policy() {
    for count in [50, 75, 100] {
        let dir = tempfile::tempdir().unwrap();
        let (mut tx, journal) = batch(dir.path(), count);
        tx.unknown.insert(
            "future_metadata".into(),
            serde_json::json!("x".repeat(270_000)),
        );
        write_journal(&journal, &tx).unwrap();
        assert!(journal_bytes(&journal, &tx.transaction_id).len() > 256 * 1024);
        let result = rollback_transaction(&mut tx, &journal, &no_cancel()).unwrap();
        assert_eq!(result.result, RollbackResult::FullyRolledBack);
        restored(&tx);
        let disk = read_journal(&journal_path(&journal, &tx.transaction_id).unwrap()).unwrap();
        assert_eq!(disk.unknown, tx.unknown);
        // Legacy overwrites one checkpoint. It does not retain O(N^2) snapshots.
        assert_eq!(std::fs::read_dir(&journal).unwrap().count(), 1);
    }
}

#[test]
fn legacy_50_75_100_enospc_before_undo_preserves_all_evidence() {
    for count in [50, 75, 100] {
        let dir = tempfile::tempdir().unwrap();
        let (mut tx, journal) = batch(dir.path(), count);
        let before = journal_bytes(&journal, &tx.transaction_id);
        let fired = Rc::new(Cell::new(0));
        let seen = fired.clone();
        let hook = install_hook(move |event, _| {
            if event == Event::BeforeSync {
                seen.set(seen.get() + 1);
                return Err(std::io::Error::from_raw_os_error(libc::ENOSPC));
            }
            Ok(())
        });
        assert!(rollback_transaction(&mut tx, &journal, &no_cancel()).is_err());
        drop(hook);
        assert_eq!(fired.get(), 1);
        assert_eq!(journal_bytes(&journal, &tx.transaction_id), before);
        for entry in &tx.entries {
            assert!(!entry.source_path.exists());
            assert_eq!(
                std::fs::read(&entry.destination_path).unwrap(),
                b"fixture contents"
            );
        }
        assert_eq!(std::fs::read_dir(&journal).unwrap().count(), 1);
    }
}

#[test]
fn legacy_50_75_100_interrupted_undo_reloads_durable_intent_and_finishes() {
    for count in [50, 75, 100] {
        let dir = tempfile::tempdir().unwrap();
        let (mut tx, journal) = batch(dir.path(), count);
        let path = journal_path(&journal, &tx.transaction_id).unwrap();
        let seen = Rc::new(Cell::new(0));
        let counter = seen.clone();
        let last_durable = Rc::new(RefCell::new(Vec::new()));
        let saved = last_durable.clone();
        let public = path.clone();
        let hook = install_hook(move |event, _| {
            if event == Event::BeforeSync {
                counter.set(counter.get() + 1);
                // Initial RollingBack, first intent, then first completion:
                // fail AFTER one actual reverse rename, before its publication.
                if counter.get() == 3 {
                    *saved.borrow_mut() = std::fs::read(&public)?;
                    return Err(std::io::Error::from_raw_os_error(libc::ENOSPC));
                }
            }
            Ok(())
        });
        assert!(rollback_transaction(&mut tx, &journal, &no_cancel()).is_err());
        drop(hook);
        assert_eq!(seen.get(), 3);
        assert_eq!(std::fs::read(&path).unwrap(), *last_durable.borrow());
        let mut disk = read_journal(&path).unwrap();
        assert_eq!(disk.entries.last().unwrap().state, EntryState::RollingBack);
        assert!(disk.entries.last().unwrap().source_path.exists());
        assert_eq!(
            disk.entries
                .iter()
                .filter(|e| e.source_path.exists())
                .count(),
            1
        );
        let retry = rollback_transaction(&mut disk, &journal, &no_cancel()).unwrap();
        assert_eq!(retry.result, RollbackResult::FullyRolledBack);
        restored(&disk);
    }
}

#[test]
fn r2_owned_receipt_cannot_be_downgraded_to_legacy_undo() {
    let dir = tempfile::tempdir().unwrap();
    let (mut tx, journal) = batch(dir.path(), 1);
    tx.unknown.insert(
        "_emuwiz_journal_receipt".into(),
        serde_json::json!({"owner":"synthetic","revision":1,"bounded":true}),
    );
    let path = journal_path(&journal, &tx.transaction_id).unwrap();
    let before = serde_json::to_vec_pretty(&tx).unwrap();
    std::fs::write(&path, &before).unwrap();
    let original = tx.clone();
    let result = rollback_transaction(&mut tx, &journal, &no_cancel());
    assert!(
        result.is_err(),
        "R2 evidence must not select the legacy writer: {result:?}"
    );
    assert_eq!(tx, original);
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(tx.entries[0].destination_path.exists());
}

#[test]
fn protected_evidence_refuses_all_legacy_entry_points_without_mutation() {
    for marker in ["receipt", "store", "lease", "pending", "v2"] {
        let dir = tempfile::tempdir().unwrap();
        let (mut tx, journal) = batch(dir.path(), 1);
        let id = tx.transaction_id.clone();
        let path = journal_path(&journal, &id).unwrap();
        match marker {
            "receipt" => {
                // Caller has NO receipt; the disk does. Do not overwrite it.
                let mut disk = tx.clone();
                disk.unknown
                    .insert("_emuwiz_journal_receipt".into(), serde_json::Value::Null);
                std::fs::write(&path, serde_json::to_vec(&disk).unwrap()).unwrap();
            }
            "store" => std::fs::create_dir(journal.join(format!(".r2-journal-{id}"))).unwrap(),
            "lease" => {
                std::fs::write(journal.join(format!(".r2-lease-{id}")), b"protected").unwrap();
            }
            "pending" => {
                std::fs::write(
                    journal.join(format!(".r2-stage-{id}-pending")),
                    b"protected",
                )
                .unwrap();
            }
            "v2" => {
                std::fs::write(journal.join("container.v2"), b"EWR2").unwrap();
            }
            _ => unreachable!(),
        }
        let before = std::fs::read(&path).unwrap();
        let original = tx.clone();
        assert!(read_journal(&path).is_err(), "{marker}");
        assert!(write_journal(&journal, &tx).is_err(), "{marker}");
        assert!(
            rollback_transaction(&mut tx, &journal, &no_cancel()).is_err(),
            "{marker}"
        );
        assert!(reconcile_recovery(&mut tx, &journal).is_err(), "{marker}");
        assert!(resolve_leave_untouched(&journal, &id).is_err(), "{marker}");
        assert!(remove_journal(&journal, &id).is_err(), "{marker}");
        let resumed = resume_exact_transaction(&mut ExactResumeExecution {
            transaction: &mut tx,
            current_generation: 1,
            current_plan_digest: String::new(),
            trusted: TrustedRoots::from_paths([dir.path()]),
            journal_dir: journal.clone(),
            cancel: &no_cancel(),
        });
        assert!(
            matches!(resumed, Err(ExactResumeError::Journal(_))),
            "{marker}"
        );
        assert_eq!(tx, original);
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(
            std::fs::read(&tx.entries[0].destination_path).unwrap(),
            b"fixture contents"
        );
        assert!(!tx.entries[0].source_path.exists());
        // A read-only observer may decode the original claim, never execute it.
        assert!(compact_recovery::Authority::decode_legacy(&before, before.len()).is_ok());
    }
}

#[test]
fn no_receipt_in_memory_does_not_authorise_apply_over_an_r2_store() {
    let dir = tempfile::tempdir().unwrap();
    let roms = dir.path().join("roms");
    let journal = dir.path().join("journal");
    std::fs::create_dir(&roms).unwrap();
    std::fs::create_dir(&journal).unwrap();
    let source = write(&roms, "a.bin");
    let p = plan(
        vec![proposal(
            source.to_str().unwrap(),
            "a.bin",
            "A.bin",
            ProposalState::Suggested,
        )],
        1,
        &roms,
    );
    let approved = approved_of(&[&source]);
    let mut tx = build_transaction(&p, &approved, 1).unwrap();
    let original = tx.clone();
    let store = journal.join(format!(".r2-journal-{}", tx.transaction_id));
    std::fs::create_dir(&store).unwrap();
    std::fs::write(store.join("pending-evidence"), b"unchanged").unwrap();
    let result = apply_transaction(&mut ApplyExecution {
        transaction: &mut tx,
        approved_paths: approved,
        current_generation: 1,
        trusted: TrustedRoots::from_paths([&roms]),
        journal_dir: journal.clone(),
        hard_conflict_mode: HardConflictMode::AbortAll,
        cancel: &no_cancel(),
        directory_policy: DirectoryPolicy::SameDirectory,
        allow_symlink_source: false,
    });
    assert!(matches!(result, Err(ApplyError::Journal(_))));
    assert_eq!(tx, original);
    assert_eq!(std::fs::read(source).unwrap(), b"fixture contents");
    assert!(!roms.join("A.bin").exists());
    assert_eq!(
        std::fs::read(store.join("pending-evidence")).unwrap(),
        b"unchanged"
    );
    assert!(!journal_path(&journal, &tx.transaction_id).unwrap().exists());
}

#[test]
fn legacy_undo_does_not_charge_or_delete_existing_unrelated_stage_evidence() {
    use std::io::{Read, Seek, SeekFrom, Write};
    let dir = tempfile::tempdir().unwrap();
    let (mut tx, journal) = batch(dir.path(), 75);
    // Model an old interrupted legacy text-publication stage, not an R2 store.
    let evidence = journal.join(".archivefs-config-write-preserved.tmp");
    let mut file = std::fs::File::create(&evidence).unwrap();
    file.set_len(129 * 1024 * 1024).unwrap();
    file.write_all(b"preserved old evidence").unwrap();
    file.seek(SeekFrom::End(-4)).unwrap();
    file.write_all(b"tail").unwrap();
    drop(file);
    let before = std::fs::metadata(&evidence).unwrap();
    assert_eq!(
        rollback_transaction(&mut tx, &journal, &no_cancel())
            .unwrap()
            .result,
        RollbackResult::FullyRolledBack
    );
    restored(&tx);
    let after = std::fs::metadata(&evidence).unwrap();
    assert_eq!(before.len(), after.len());
    assert_eq!(before.modified().unwrap(), after.modified().unwrap());
    let mut file = std::fs::File::open(&evidence).unwrap();
    let mut head = [0; 22];
    file.read_exact(&mut head).unwrap();
    assert_eq!(&head, b"preserved old evidence");
    file.seek(SeekFrom::End(-4)).unwrap();
    let mut tail = [0; 4];
    file.read_exact(&mut tail).unwrap();
    assert_eq!(&tail, b"tail");
}
