//! Recovery reconciliation must never rewrite a transaction an operation in
//! this process is still running (DAT Sources reconciles on every frame while
//! its own Quick Rename apply runs). Private temporary fixtures only.
#![cfg(target_os = "linux")]

use super::*;
use crate::dat::rename_apply::executor::set_test_before_rename_hook;
use crate::dat::rename_apply::journal::{LIVE_ELSEWHERE, LIVE_LOCK_SUFFIX};
use crate::safe_read::TrustedRoots;
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

/// The reconcile claim right after a release. The live lock is a `flock`:
/// a helper process another test starts at that instant holds an inherited
/// copy of the descriptor until its `exec`, so the claim can still be
/// refused for a moment. `begin_reconcile` rightly never waits (recovery
/// runs every frame and looks again next time), so a test that expects the
/// claim straight after a release asks for up to two seconds. A test that
/// expects a refusal (`None`) stays immediate.
fn claim_after_release(journal_dir: &Path, id: &str) -> Option<super::journal::ReconcileGuard> {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        if let Some(guard) = super::journal::begin_reconcile(journal_dir, id) {
            return Some(guard);
        }
        if std::time::Instant::now() >= until {
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// A private journal folder for registry tests (it holds only the
/// cross-process lock files the live marks create).
fn dir() -> &'static Path {
    static DIR: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    DIR.get_or_init(|| tempfile::tempdir().unwrap()).path()
}

/// The same id in two journal folders is two transactions.
#[test]
fn the_same_id_in_another_folder_is_not_live() {
    let id = new_transaction_id(4);
    let _live = mark_transaction_live(dir(), &id).unwrap();
    assert!(is_transaction_live(dir(), &id));
    assert!(!is_transaction_live(
        Path::new("/nonexistent/other-journals"),
        &id
    ));
    assert!(claim_after_release(Path::new("/nonexistent/other-journals"), &id).is_some());
}

struct Fixture {
    temp: tempfile::TempDir,
    journal_dir: PathBuf,
    transaction: RenameTransaction,
    approved: BTreeSet<String>,
}

fn fixture(count: usize) -> Fixture {
    let temp = tempfile::tempdir().unwrap();
    let roms = temp.path().join("roms");
    std::fs::create_dir(&roms).unwrap();
    let journal_dir = temp.path().join("journal");
    std::fs::create_dir(&journal_dir).unwrap();
    let mut entries = Vec::new();
    let mut approved = BTreeSet::new();
    for n in 0..count {
        let source = roms.join(format!("game{n}.bin"));
        std::fs::write(&source, format!("synthetic game {n}")).unwrap();
        approved.insert(source.to_string_lossy().into_owned());
        let entry: TransactionEntry = serde_json::from_value(serde_json::json!({
            "source_path": source,
            "destination_path": roms.join(format!("Game {n} (Europe).bin")),
            "original_basename": format!("game{n}.bin"),
            "proposed_basename": format!("Game {n} (Europe).bin"),
            "identity": capture_identity(&source).unwrap()
        }))
        .unwrap();
        entries.push(entry);
    }
    let transaction = RenameTransaction {
        transaction_id: new_transaction_id(1),
        plan_generation: 1,
        classifier_version: Some(crate::dat::classification::CLASSIFIER_VERSION.to_string()),
        created_at_unix: 1,
        source_scan_root: roms.to_string_lossy().into_owned(),
        state: TransactionState::Planned,
        entries,
        created_directories: Vec::new(),
        recovery_resolution: None,
        recovery_resolved_at_unix: None,
        unknown: Default::default(),
    };
    Fixture {
        temp,
        journal_dir,
        transaction,
        approved,
    }
}

fn apply(f: &mut Fixture) -> Result<ApplyOutcome, ApplyError> {
    let cancel = AtomicBool::new(false);
    apply_transaction(&mut ApplyExecution {
        transaction: &mut f.transaction,
        approved_paths: f.approved.clone(),
        current_generation: 1,
        trusted: TrustedRoots::from_paths([f.temp.path()]),
        journal_dir: f.journal_dir.clone(),
        hard_conflict_mode: HardConflictMode::AbortAll,
        cancel: &cancel,
        directory_policy: DirectoryPolicy::SameDirectory,
        allow_symlink_source: false,
    })
}

thread_local! {
    static PROBE_JOURNAL: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    static PROBE_SEEN: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// Runs exactly where a frame's reconcile would land: after the apply has
/// journalled the entry as in flight and before its rename.
fn reconcile_mid_apply(_source: &Path) {
    let path = PROBE_JOURNAL.with(|p| p.borrow().clone()).unwrap();
    let before = std::fs::read(&path).unwrap();
    let mut on_disk = read_journal(&path).unwrap();
    let in_flight = on_disk
        .entries
        .iter()
        .any(|entry| entry.state == EntryState::Applying);
    let result = reconcile_recovery(&mut on_disk, path.parent().unwrap());
    let after = std::fs::read(&path).unwrap();
    PROBE_SEEN.with(|seen| {
        seen.borrow_mut().push(format!(
            "in_flight={in_flight} refused={} unchanged={}",
            result.is_err(),
            before == after
        ))
    });
}

#[test]
fn reconcile_during_the_apply_refuses_and_leaves_the_live_journal_alone() {
    let mut f = fixture(1);
    let path = journal_path(&f.journal_dir, &f.transaction.transaction_id).unwrap();
    PROBE_JOURNAL.with(|p| *p.borrow_mut() = Some(path.clone()));
    PROBE_SEEN.with(|seen| seen.borrow_mut().clear());
    set_test_before_rename_hook(Some(reconcile_mid_apply));
    let outcome = apply(&mut f).expect("the apply completes");
    set_test_before_rename_hook(None);
    assert_eq!(
        PROBE_SEEN.with(|seen| seen.borrow().clone()),
        vec!["in_flight=true refused=true unchanged=true".to_string()],
        "a reconcile racing the live apply must not rewrite its journal"
    );
    assert_eq!(outcome.transaction.state, TransactionState::Applied);
    let persisted = read_journal(&path).unwrap();
    assert_eq!(persisted.state, TransactionState::Applied);
    assert!(
        persisted
            .entries
            .iter()
            .all(|entry| entry.state == EntryState::Applied),
        "an entry the apply renamed is never journalled as skipped"
    );
    assert!(!is_transaction_live(
        &f.journal_dir,
        &f.transaction.transaction_id
    ));
}

#[test]
fn an_interrupted_transaction_is_reconciled_once_nothing_runs_it() {
    let mut f = fixture(1);
    let entry = &mut f.transaction.entries[0];
    entry.state = EntryState::Applying;
    let source = entry.source_path.clone();
    f.transaction.state = TransactionState::Applying;
    write_journal(&f.journal_dir, &f.transaction).unwrap();
    {
        let _live = mark_transaction_live(&f.journal_dir, &f.transaction.transaction_id).unwrap();
        let mut copy = f.transaction.clone();
        assert!(reconcile_recovery(&mut copy, &f.journal_dir).is_err());
        assert_eq!(copy, f.transaction, "a refused reconcile changes nothing");
    }
    // Ordinary legacy recovery still works once the operation is gone.
    let issues = reconcile_recovery(&mut f.transaction, &f.journal_dir).unwrap();
    assert_eq!(issues.len(), 1);
    assert_eq!(f.transaction.entries[0].state, EntryState::Skipped);
    assert!(source.exists());
    let persisted =
        read_journal(&journal_path(&f.journal_dir, &f.transaction.transaction_id).unwrap())
            .unwrap();
    assert_eq!(
        persisted, f.transaction,
        "the legacy journal write still lands"
    );
}

#[test]
fn live_marks_nest_and_are_released_even_by_a_panic() {
    let id = new_transaction_id(2);
    let outer = mark_transaction_live(dir(), &id).unwrap();
    let inner = mark_transaction_live(dir(), &id).unwrap();
    drop(inner);
    assert!(
        is_transaction_live(dir(), &id),
        "the outer operation still runs"
    );
    drop(outer);
    assert!(!is_transaction_live(dir(), &id));
    let moved = id.clone();
    let panicked = std::thread::spawn(move || {
        let _live = mark_transaction_live(dir(), &moved).unwrap();
        panic!("synthetic operation failure");
    })
    .join();
    assert!(panicked.is_err());
    assert!(
        !is_transaction_live(dir(), &id),
        "a panicking operation does not pin its mark"
    );
}

/// The GUI shape: one thread applies, another reconciles everything in the
/// journal folder in a loop, as the DAT Sources page does on every frame.
#[test]
fn a_concurrent_recovery_poll_never_breaks_or_rewrites_a_running_apply() {
    for _round in 0..5 {
        let mut f = fixture(24);
        let dir = f.journal_dir.clone();
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let poller = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    let (mut found, _) = find_rollbackable_transactions(&dir);
                    for transaction in &mut found {
                        let _ = reconcile_recovery(transaction, &dir);
                    }
                }
            })
        };
        let outcome = apply(&mut f);
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        poller.join().unwrap();
        let outcome = outcome.expect("the apply's own journal writes are never refused");
        assert_eq!(outcome.transaction.state, TransactionState::Applied);
        let persisted =
            read_journal(&journal_path(&f.journal_dir, &f.transaction.transaction_id).unwrap())
                .unwrap();
        assert_eq!(persisted.state, TransactionState::Applied);
        assert!(
            persisted
                .entries
                .iter()
                .all(|e| e.state == EntryState::Applied)
        );
    }
}

/// The window the first review found: a reconcile that already passed its
/// check when the operation starts. The operation waits for it to finish
/// instead of running underneath a stale snapshot, and a reconcile cannot
/// start while the operation runs.
#[test]
fn an_operation_starting_mid_reconcile_waits_for_it() {
    let id = new_transaction_id(3);
    let reconciling = claim_after_release(dir(), &id).expect("nothing runs it");
    let started = std::sync::Arc::new(AtomicBool::new(false));
    let operation = {
        let (id, started) = (id.clone(), started.clone());
        std::thread::spawn(move || {
            let _live = mark_transaction_live(dir(), &id).unwrap();
            started.store(true, std::sync::atomic::Ordering::SeqCst);
            assert!(super::journal::begin_reconcile(dir(), &id).is_none());
        })
    };
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert!(
        !started.load(std::sync::atomic::Ordering::SeqCst),
        "the operation must not start while the reconcile holds the transaction"
    );
    drop(reconciling);
    operation.join().unwrap();
    assert!(started.load(std::sync::atomic::Ordering::SeqCst));
    assert!(!is_transaction_live(dir(), &id));
    assert!(claim_after_release(dir(), &id).is_some());
}

/// Nested runners: quarantine rollback holds its own mark around the shared
/// rollback engine's; the transaction stays live until the outer one ends.
#[test]
fn the_real_quarantine_rollback_runner_releases_its_nested_marks() {
    let mut f = fixture(1);
    apply(&mut f).unwrap();
    let id = f.transaction.transaction_id.clone();
    let cancel = AtomicBool::new(false);
    let root = PathBuf::from(&f.transaction.source_scan_root);
    let _ = crate::repair::rollback_quarantine_transaction(
        &mut f.transaction,
        &f.journal_dir,
        &cancel,
        &root,
    );
    assert!(!is_transaction_live(&f.journal_dir, &id));
    assert!(claim_after_release(&f.journal_dir, &id).is_some());
}

/// Review L1: an operation that starts and finishes between the caller's
/// snapshot and the reconcile claim. The stale snapshot is refused, and the
/// finished journal stays as the operation left it.
#[test]
fn a_snapshot_older_than_the_journal_is_refused_not_written_back() {
    let mut f = fixture(1);
    f.transaction.entries[0].state = EntryState::Applying;
    f.transaction.state = TransactionState::Applying;
    write_journal(&f.journal_dir, &f.transaction).unwrap();
    let path = journal_path(&f.journal_dir, &f.transaction.transaction_id).unwrap();
    let mut snapshot = read_journal(&path).unwrap();
    // The operation completes in the gap.
    let mut finished = f.transaction.clone();
    finished.entries[0].state = EntryState::Applied;
    finished.state = TransactionState::Applied;
    write_journal(&f.journal_dir, &finished).unwrap();
    let before = std::fs::read(&path).unwrap();
    let untouched = snapshot.clone();
    assert!(reconcile_recovery(&mut snapshot, &f.journal_dir).is_err());
    assert_eq!(snapshot, untouched, "the refused snapshot is not changed");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "the finished journal is kept"
    );
}

/// The lock of `id` taken through a separate open, as a second EmuWiz would.
fn held_elsewhere(journal_dir: &Path, id: &str) -> std::fs::File {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(journal_dir.join(format!("{id}{LIVE_LOCK_SUFFIX}")))
        .unwrap();
    file.try_lock().unwrap();
    file
}

/// ORACLE (2026-12-24): a second EmuWiz must never settle a running change.
#[test]
fn a_change_running_in_another_window_is_neither_settled_nor_started_twice() {
    let journals = tempfile::tempdir().unwrap();
    let id = new_transaction_id(5);
    let other = held_elsewhere(journals.path(), &id);
    assert!(
        super::journal::begin_reconcile(journals.path(), &id).is_none(),
        "held elsewhere: recovery review changes nothing"
    );
    assert_eq!(
        mark_transaction_live(journals.path(), &id).err().as_deref(),
        Some(LIVE_ELSEWHERE),
        "and the run does not start here"
    );
    drop(other);
    assert!(
        claim_after_release(journals.path(), &id).is_some(),
        "released: an interrupted run settles as before"
    );
}

/// A run here holds the lock until its guard is dropped; nested marks of the
/// same run share it; afterwards the file stays and is free.
#[test]
fn the_lock_is_held_for_the_whole_run_and_released_after() {
    let journals = tempfile::tempdir().unwrap();
    let id = new_transaction_id(6);
    let lock = journals.path().join(format!("{id}{LIVE_LOCK_SUFFIX}"));
    let outer = mark_transaction_live(journals.path(), &id).unwrap();
    let inner = mark_transaction_live(journals.path(), &id).unwrap();
    let probe = std::fs::File::open(&lock).unwrap();
    assert!(matches!(
        probe.try_lock(),
        Err(std::fs::TryLockError::WouldBlock)
    ));
    drop(inner);
    assert!(matches!(
        probe.try_lock(),
        Err(std::fs::TryLockError::WouldBlock)
    ));
    drop(outer);
    probe.try_lock().expect("released with the last guard");
    drop(probe);
    // No journal was ever written (a run its checks refused): the lock file
    // it made is gone again. With a journal it stays (next test).
    assert!(!lock.exists(), "a refused run leaves no file behind");
}

/// Once the run's journal exists, its lock file is never removed.
#[test]
fn the_lock_file_of_a_run_with_a_journal_stays() {
    let mut f = fixture(1);
    f.transaction.state = TransactionState::Applying;
    let id = f.transaction.transaction_id.clone();
    let live = mark_transaction_live(&f.journal_dir, &id).unwrap();
    write_journal(&f.journal_dir, &f.transaction).unwrap();
    drop(live);
    assert!(
        f.journal_dir
            .join(format!("{id}{LIVE_LOCK_SUFFIX}"))
            .is_file()
    );
}

/// ORACLE (2026-12-24): a journal folder that is away for now is never made
/// anew by the lock; the run is excluded within this process only, and
/// recovery review meets the missing folder as before.
#[test]
fn the_lock_never_creates_a_missing_journal_folder() {
    let root = tempfile::tempdir().unwrap();
    let away = root.path().join("journals");
    let id = new_transaction_id(10);
    let live = mark_transaction_live(&away, &id).expect("runs, as before locks");
    assert!(!away.exists(), "the folder was not made");
    drop(live);
    assert!(claim_after_release(&away, &id).is_some());
    assert!(!away.exists());
}

/// EmuWiz ended mid-run: the lock file is left behind, nobody holds it, and
/// recovery review settles the run as before.
#[test]
fn a_lock_file_left_by_a_crashed_run_does_not_block_settling() {
    let journals = tempfile::tempdir().unwrap();
    let id = new_transaction_id(7);
    std::fs::write(journals.path().join(format!("{id}{LIVE_LOCK_SUFFIX}")), b"").unwrap();
    assert!(claim_after_release(journals.path(), &id).is_some());
}

/// A program started while a run holds the lock (an emulator) never
/// inherits it.
#[test]
fn a_started_program_does_not_inherit_the_lock() {
    let journals = tempfile::tempdir().unwrap();
    let id = new_transaction_id(8);
    let _live = mark_transaction_live(journals.path(), &id).unwrap();
    let out = std::process::Command::new("sh")
        .arg("-c")
        .arg("for f in /proc/$$/fd/*; do readlink \"$f\"; done")
        .output()
        .unwrap();
    let open = String::from_utf8_lossy(&out.stdout);
    assert!(!open.contains(LIVE_LOCK_SUFFIX), "{open}");
}

/// History holds a copy read before recovery review settled the journal
/// (EmuWiz ended mid-run, then History was opened). The settle is counted
/// for that folder, so History reads again; a review that changes nothing
/// is not counted.
#[test]
fn settling_an_interrupted_journal_is_counted_so_history_reads_it_again() {
    let mut f = fixture(1);
    f.transaction.entries[0].state = EntryState::Applying;
    f.transaction.state = TransactionState::Applying;
    write_journal(&f.journal_dir, &f.transaction).unwrap();
    let before = super::reconcile::settled_generation(&f.journal_dir);
    let anywhere = super::reconcile::settled_anywhere();
    reconcile_recovery(&mut f.transaction, &f.journal_dir).unwrap();
    assert_eq!(
        super::reconcile::settled_generation(&f.journal_dir),
        before + 1
    );
    assert!(super::reconcile::settled_anywhere() > anywhere);
    reconcile_recovery(&mut f.transaction, &f.journal_dir).unwrap();
    assert_eq!(
        super::reconcile::settled_generation(&f.journal_dir),
        before + 1,
        "nothing left to settle: not counted again"
    );
}

/// Review B3 (2026-12-24): recovery review keeps the lock for its whole
/// read-classify-write span, so another EmuWiz can neither start the
/// transaction (an Undo) nor settle it at the same time.
#[test]
fn recovery_review_holds_the_lock_until_it_ends() {
    let journals = tempfile::tempdir().unwrap();
    let id = new_transaction_id(9);
    let reviewing = claim_after_release(journals.path(), &id).expect("free");
    let other =
        std::fs::File::open(journals.path().join(format!("{id}{LIVE_LOCK_SUFFIX}"))).unwrap();
    assert!(
        matches!(other.try_lock(), Err(std::fs::TryLockError::WouldBlock)),
        "a second EmuWiz finds it taken"
    );
    drop(reviewing);
    other.try_lock().expect("released when the review ends");
}

/// Review B3: a journal changed between the caller's read and the claim (an
/// Undo in another window ran in between) is never written over.
#[test]
fn a_journal_changed_before_the_claim_is_not_written_over() {
    let mut f = fixture(1);
    f.transaction.entries[0].state = EntryState::Applying;
    f.transaction.state = TransactionState::Applying;
    write_journal(&f.journal_dir, &f.transaction).unwrap();
    let mut stale = f.transaction.clone();
    // Meanwhile another window's Undo wrote its own state.
    let mut newer = f.transaction.clone();
    newer.state = TransactionState::RollingBack;
    write_journal(&f.journal_dir, &newer).unwrap();
    assert!(reconcile_recovery(&mut stale, &f.journal_dir).is_err());
    let path = journal_path(&f.journal_dir, &f.transaction.transaction_id).unwrap();
    assert_eq!(
        read_journal(&path).unwrap(),
        newer,
        "the newer journal stays"
    );
}
