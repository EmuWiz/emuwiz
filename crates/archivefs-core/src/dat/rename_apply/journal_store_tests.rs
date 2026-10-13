use super::*;
use std::os::fd::FromRawFd;
use std::os::unix::process::CommandExt;

fn pipe() -> (File, File) {
    let mut fds = [0; 2];
    // SAFETY: writable two-element output; each successful fd is owned below.
    assert_eq!(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
    unsafe { (File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1])) }
}

#[test]
fn forked_child_cannot_extend_released_operation_or_checkpoint_locks() {
    let root = tempfile::tempdir().unwrap();
    let operation = lease(root.path(), "fork-test").unwrap();
    let directory = Directory::open(root.path()).unwrap();
    directory.lock().unwrap();
    let control_path = root.path().join("raw-flock-control");
    let control = File::create(&control_path).unwrap();
    // SAFETY: live fd; this control intentionally has no explicit unlock Drop.
    assert_eq!(
        unsafe { libc::flock(control.as_raw_fd(), libc::LOCK_EX) },
        0
    );
    let (mut ready_read, ready_write) = pipe();
    let (release_read, mut release_write) = pipe();
    let child = std::thread::spawn(move || {
        let mut command = std::process::Command::new("/bin/true");
        let ready = ready_write.as_raw_fd();
        let release = release_read.as_raw_fd();
        // SAFETY: pre_exec performs only async-signal-safe read/write syscalls
        // on inherited descriptors. No allocation, Rust locks or destructors.
        unsafe {
            command.pre_exec(move || {
                let byte = [1u8];
                if libc::write(ready, byte.as_ptr().cast(), 1) != 1 {
                    return Err(io::Error::last_os_error());
                }
                let mut release_byte = [0u8];
                if libc::read(release, release_byte.as_mut_ptr().cast(), 1) != 1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let status = command.status();
        drop(ready_write);
        drop(release_read);
        status
    });
    ready_read.read_exact(&mut [0u8]).unwrap();
    drop(operation);
    drop(directory);
    drop(control);
    let next_operation = lease(root.path(), "fork-test");
    let next_directory = Directory::open(root.path()).unwrap();
    let checkpoint_result = next_directory.lock();
    let control = File::open(control_path).unwrap();
    // A raw close-only flock remains locked by the pre-exec child. This
    // control proves the schedule would reproduce the original failure.
    let raw_result = unsafe { libc::flock(control.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    release_write.write_all(&[1]).unwrap();
    assert!(child.join().unwrap().unwrap().success());
    assert_ne!(
        raw_result, 0,
        "the inherited-fd control must still be locked"
    );
    assert!(next_operation.is_ok());
    assert!(checkpoint_result.is_ok());
}

#[test]
fn history_discovery_does_not_inspect_an_active_operations_checkpoint_store() {
    let root = tempfile::tempdir().unwrap();
    let _operation = lease(root.path(), "active-history").unwrap();
    fs::create_dir(root.path().join(".r2-journal-active-history")).unwrap();
    let path = root.path().to_owned();
    let problems = std::thread::spawn(move || {
        let mut transactions = Vec::new();
        let mut problems = Vec::new();
        recover(&path, &mut transactions, &mut problems);
        assert!(transactions.is_empty());
        problems
    })
    .join()
    .unwrap();
    assert_eq!(problems.len(), 1);
    assert!(
        problems[0].contains("transaction is active"),
        "{problems:?}"
    );
    // The incomplete store belongs to the live writer; discovery must refuse
    // before inspecting it or acquiring its checkpoint lock.
    assert!(!problems[0].contains("incomplete journal reservation"));
}

fn empty_transaction() -> RenameTransaction {
    serde_json::from_value(serde_json::json!({
        "transaction_id": "capacity-test", "plan_generation": 1,
        "created_at_unix": 1, "source_scan_root": "/synthetic",
        "entries": []
    }))
    .unwrap()
}

#[test]
fn storage_admission_includes_undo_and_rejects_large_batches_and_low_space() {
    let root = tempfile::tempdir().unwrap();
    let directory = Directory::open(root.path()).unwrap();
    assert!(
        capacity::admit(&directory, 51)
            .unwrap_err()
            .to_string()
            .contains("at most 50")
    );
    // Enough for a typical 50-entry Apply (~34MB), not its bounded Apply+Undo.
    capacity::FREE_BYTES.with(|v| v.set(Some(64 * 1024 * 1024)));
    let result = capacity::admit(&directory, 50);
    capacity::FREE_BYTES.with(|v| v.set(None));
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("insufficient free space")
    );
    capacity::admit(&directory, 50).unwrap();
}

#[test]
fn storage_refusals_preserve_public_journal_receipt_and_all_prior_snapshots() {
    let root = tempfile::tempdir().unwrap();
    let mut tx = empty_transaction();
    write(root.path(), &mut tx).unwrap();
    let public = root.path().join("capacity-test.json");
    let bytes = fs::read(&public).unwrap();
    let expected = receipt(&tx).unwrap();
    let store = root.path().join(".r2-journal-capacity-test");
    let snapshot = fs::read(store.join(snapshot_name(0))).unwrap();
    capacity::FREE_BYTES.with(|v| v.set(Some(0)));
    let result = write(root.path(), &mut tx);
    capacity::FREE_BYTES.with(|v| v.set(None));
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("insufficient free space")
    );
    assert_eq!(fs::read(&public).unwrap(), bytes);
    assert_eq!(receipt(&tx).unwrap(), expected);
    assert_eq!(fs::read(store.join(snapshot_name(0))).unwrap(), snapshot);
    assert_eq!(fs::read_dir(&store).unwrap().count(), 1);

    tx.unknown.insert(
        "large".into(),
        "x".repeat(capacity::MAX_SNAPSHOT as usize).into(),
    );
    assert!(
        write(root.path(), &mut tx)
            .unwrap_err()
            .to_string()
            .contains("snapshot exceeds")
    );
    assert_eq!(fs::read(&public).unwrap(), bytes);
    tx.unknown.remove("large");
    // Sparse retained evidence counts by logical size too; never deleted.
    let pending = store.join("pending-interrupted");
    File::create(&pending)
        .unwrap()
        .set_len(capacity::MAX_RETAINED)
        .unwrap();
    assert!(
        write(root.path(), &mut tx)
            .unwrap_err()
            .to_string()
            .contains("retained evidence")
    );
    assert_eq!(fs::metadata(pending).unwrap().len(), capacity::MAX_RETAINED);
    assert_eq!(fs::read(&public).unwrap(), bytes);
    assert_eq!(fs::read(store.join(snapshot_name(0))).unwrap(), snapshot);
}

#[test]
fn low_space_initial_admission_creates_no_snapshot_or_public_journal() {
    let root = tempfile::tempdir().unwrap();
    let mut tx = empty_transaction();
    capacity::FREE_BYTES.with(|v| v.set(Some(0)));
    let result = write(root.path(), &mut tx);
    capacity::FREE_BYTES.with(|v| v.set(None));
    assert!(result.is_err());
    assert!(!root.path().join("capacity-test.json").exists());
    assert!(!root.path().join(".r2-journal-capacity-test").exists());
    assert!(receipt(&tx).unwrap().is_none());
}

#[test]
fn inherited_lease_and_directory_destructors_do_not_unlock_shared_descriptions() {
    let root = tempfile::tempdir().unwrap();
    let operation = lease(root.path(), "destructor").unwrap();
    let directory = Directory::open(root.path()).unwrap();
    directory.lock().unwrap();
    // A duplicated fd has exactly the same flock/open-description relationship
    // as a fork-inherited fd. PID 0 cannot be this test's acquiring process.
    drop(LeaseFile {
        file: operation._file.file.try_clone().unwrap(),
        process: 0,
        recovery_checkpoints: std::cell::Cell::new(None),
    });
    drop(Directory {
        file: directory.file.try_clone().unwrap(),
        path: root.path().into(),
        process: 0,
    });
    let path = root.path().to_owned();
    std::thread::spawn(move || {
        assert!(lease(&path, "destructor").is_err());
        assert!(Directory::open(&path).unwrap().lock().is_err());
    })
    .join()
    .unwrap();
    drop(operation);
    drop(directory);
    assert!(lease(root.path(), "destructor").is_ok());
    assert!(Directory::open(root.path()).unwrap().lock().is_ok());
}

#[test]
fn recovery_allowance_arithmetic_rejects_overflow() {
    assert!(capacity::allowance(u64::MAX).is_err());
    assert_eq!(capacity::allowance(0).unwrap(), 0);
}

#[test]
fn recovery_pass_does_not_survive_lease_release_or_fork_identity() {
    let root = tempfile::tempdir().unwrap();
    let mut tx = empty_transaction();
    write(root.path(), &mut tx).unwrap();
    let pass = recovery_capacity(root.path(), &tx).unwrap().unwrap();
    assert!(pass.0._file.recovery_checkpoints.get().is_some());
    assert!(recovery_capacity(root.path(), &tx).is_err());
    let file = pass.0._file.clone();
    drop(pass);
    assert_eq!(file.recovery_checkpoints.get(), None);
    // A fork-inherited pass cannot pass the existing process binding. The
    // real fork/destructor coverage remains in the existing regression suite.
    assert!(process_bound(0).is_err());
    drop(file);
    assert!(recovery_capacity(root.path(), &tx).is_ok());
}
