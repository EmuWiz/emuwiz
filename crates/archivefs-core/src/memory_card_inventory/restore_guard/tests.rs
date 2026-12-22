//! Guarded PS2 PSU restore tests. Every card, PSU, backup and journal is a
//! disposable synthetic file in a temporary directory; no real memory card,
//! save or emulator profile is ever read or written.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::os::unix::fs::PermissionsExt;

use super::super::tests::{ps2_fixture, ps2_inventory_fixture};
use super::*;

const CLUSTER: usize = 1024;

struct Fixed(EmulatorQuiescence);
impl QuiescenceProvider for Fixed {
    fn observe(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
        self.0
    }
}

/// Reports each queued state once, then repeats the last one.
struct Sequence(RefCell<VecDeque<EmulatorQuiescence>>);
impl Sequence {
    fn new(states: &[EmulatorQuiescence]) -> Self {
        Self(RefCell::new(states.iter().copied().collect()))
    }
}
impl QuiescenceProvider for Sequence {
    fn observe(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
        let mut queue = self.0.borrow_mut();
        if queue.len() > 1 {
            queue.pop_front().unwrap()
        } else {
            *queue.front().unwrap()
        }
    }
}

const CLOSED: Fixed = Fixed(EmulatorQuiescence::Closed);

struct World {
    dir: tempfile::TempDir,
    card: PathBuf,
    psu: PathBuf,
    backup: PathBuf,
    journals: PathBuf,
    original: Vec<u8>,
}

impl World {
    fn new() -> Self {
        Self::with_card(ps2_inventory_fixture())
    }

    fn with_card(original: Vec<u8>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let card = dir.path().join("Mcd001.ps2");
        fs::write(&card, &original).unwrap();
        let journals = dir.path().join("journals");
        fs::create_dir(&journals).unwrap();
        let inventory = inspect_memory_card(&card).unwrap();
        let psu = dir.path().join("save.psu");
        if let Some(inv) = &inventory.ps2_inventory
            && let Some(save) = inv.save_directories.first()
        {
            let export = plan_ps2_psu_export(&inventory, save, &psu).unwrap();
            apply_ps2_psu_export(&export).unwrap();
        }
        let backup = dir.path().join("before-restore.card");
        Self {
            dir,
            card,
            psu,
            backup,
            journals,
            original,
        }
    }

    fn plan(&self) -> Ps2PsuRestorePlan {
        let card = inspect_memory_card(&self.card).unwrap();
        plan_ps2_psu_restore(&card, &self.psu, &self.backup, true).unwrap()
    }

    fn options(&self) -> Ps2RestoreGuardOptions {
        Ps2RestoreGuardOptions {
            journal_dir: self.journals.clone(),
            unix_seconds: 1_700_000_000,
        }
    }

    fn apply(&self) -> Result<Ps2GuardedRestore, Ps2PsuRestoreError> {
        apply_ps2_psu_restore_guarded(&self.plan(), &CLOSED, &self.options())
    }

    fn apply_hooked(
        &self,
        provider: &dyn QuiescenceProvider,
        hook: &dyn Fn(Ps2RestoreStep) -> std::io::Result<()>,
    ) -> Result<Ps2GuardedRestore, Ps2PsuRestoreError> {
        apply_with_hook(&self.plan(), provider, &self.options(), hook)
    }

    fn card_bytes(&self) -> Vec<u8> {
        fs::read(&self.card).unwrap()
    }

    fn journal_files(&self) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = fs::read_dir(&self.journals)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .collect();
        files.sort();
        files
    }

    fn only_journal(&self) -> Ps2RestoreJournal {
        let files = self.journal_files();
        assert_eq!(files.len(), 1, "{files:?}");
        load_ps2_restore_journal(&files[0]).unwrap()
    }

    fn stray_temp_files(&self) -> Vec<String> {
        fs::read_dir(self.dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(STAGE_PREFIX) || n.contains(".tmp"))
            .collect()
    }
}

fn crash(step: Ps2RestoreStep, at: Ps2RestoreStep) -> std::io::Result<()> {
    if step == at {
        Err(std::io::Error::new(
            std::io::ErrorKind::Interrupted,
            SIMULATED_CRASH,
        ))
    } else {
        Ok(())
    }
}

fn fail_at(step: Ps2RestoreStep, at: Ps2RestoreStep) -> std::io::Result<()> {
    if step == at {
        Err(std::io::Error::other("injected failure"))
    } else {
        Ok(())
    }
}

fn flip(path: &Path, offset: usize) {
    let mut bytes = fs::read(path).unwrap();
    bytes[offset] ^= 0xff;
    fs::write(path, bytes).unwrap();
}

// ---------------------------------------------------------------- quiescence

#[test]
fn a_running_emulator_refuses_before_any_write() {
    let world = World::new();
    let result = apply_ps2_psu_restore_guarded(
        &world.plan(),
        &Fixed(EmulatorQuiescence::Running),
        &world.options(),
    );
    assert_eq!(result.unwrap_err(), Ps2PsuRestoreError::EmulatorRunning);
    assert_eq!(world.card_bytes(), world.original);
    assert!(!world.backup.exists());
    assert!(world.journal_files().is_empty());
}

#[test]
fn an_unknown_emulator_state_refuses_before_any_write() {
    let world = World::new();
    let result = apply_ps2_psu_restore_guarded(
        &world.plan(),
        &Fixed(EmulatorQuiescence::Unknown),
        &world.options(),
    );
    assert_eq!(
        result.unwrap_err(),
        Ps2PsuRestoreError::EmulatorStateUnknown
    );
    assert_eq!(world.card_bytes(), world.original);
    assert!(!world.backup.exists() && world.journal_files().is_empty());
}

#[test]
fn an_emulator_starting_during_staging_is_caught_at_the_final_recheck() {
    let world = World::new();
    // Observation 1 (entry) is Closed; observation 2 (just before the rename) is Running.
    let provider = Sequence::new(&[EmulatorQuiescence::Closed, EmulatorQuiescence::Running]);
    let result = world.apply_hooked(&provider, &|_| Ok(()));
    assert_eq!(result.unwrap_err(), Ps2PsuRestoreError::EmulatorRunning);
    assert_eq!(world.card_bytes(), world.original);
    // The verified backup is retained; the staged temp is cleaned; the journal says why.
    assert_eq!(fs::read(&world.backup).unwrap(), world.original);
    assert!(world.stray_temp_files().is_empty());
    assert_eq!(world.only_journal().phase, Ps2RestorePhase::Abandoned);
}

#[test]
fn undo_also_refuses_while_the_emulator_is_running_or_unknown() {
    let world = World::new();
    let applied = world.apply().unwrap();
    let post = world.card_bytes();
    for (state, error) in [
        (
            EmulatorQuiescence::Running,
            Ps2PsuRestoreError::EmulatorRunning,
        ),
        (
            EmulatorQuiescence::Unknown,
            Ps2PsuRestoreError::EmulatorStateUnknown,
        ),
    ] {
        let result = undo_ps2_psu_restore_guarded(&applied.journal_path, &Fixed(state), 1);
        assert_eq!(result.unwrap_err(), error);
        assert_eq!(world.card_bytes(), post);
        assert_eq!(
            load_ps2_restore_journal(&applied.journal_path)
                .unwrap()
                .phase,
            Ps2RestorePhase::Published
        );
    }
}

// ------------------------------------------------------------ external edits

#[test]
fn a_card_changed_between_review_and_apply_is_refused_without_side_effects() {
    let world = World::new();
    let plan = world.plan();
    flip(&world.card, 100);
    let edited = world.card_bytes();
    let result = apply_ps2_psu_restore_guarded(&plan, &CLOSED, &world.options());
    assert_eq!(result.unwrap_err(), Ps2PsuRestoreError::CardChanged);
    assert_eq!(world.card_bytes(), edited);
    assert!(!world.backup.exists() && world.journal_files().is_empty());
}

#[test]
fn a_card_changed_during_staging_is_refused_and_the_edit_survives() {
    let world = World::new();
    let card = world.card.clone();
    let result = world.apply_hooked(&CLOSED, &|step| {
        if step == Ps2RestoreStep::AfterStaged {
            flip(&card, 5000);
        }
        Ok(())
    });
    assert_eq!(result.unwrap_err(), Ps2PsuRestoreError::CardChanged);
    let mut expected = world.original.clone();
    expected[5000] ^= 0xff;
    assert_eq!(
        world.card_bytes(),
        expected,
        "the external edit must survive"
    );
    assert_eq!(fs::read(&world.backup).unwrap(), world.original);
    assert!(world.stray_temp_files().is_empty());
    assert_eq!(world.only_journal().phase, Ps2RestorePhase::Abandoned);
}

#[test]
fn a_card_replaced_immediately_before_publication_is_never_overwritten() {
    let world = World::new();
    let card = world.card.clone();
    let replacement_path = world.dir.path().join("replacement.tmp");
    let mut replacement = world.original.clone();
    replacement[9000] = 0x42;
    let wanted = replacement.clone();
    // Fires after the final recheck: a different file takes the card's place.
    let result = world.apply_hooked(&CLOSED, &|step| {
        if step == Ps2RestoreStep::BeforeRename {
            fs::write(&replacement_path, &replacement).unwrap();
            fs::rename(&replacement_path, &card).unwrap();
        }
        Ok(())
    });
    assert_eq!(result.unwrap_err(), Ps2PsuRestoreError::CardChanged);
    assert_eq!(
        world.card_bytes(),
        wanted,
        "the replacement must be preserved exactly"
    );
    assert!(world.stray_temp_files().is_empty());
    assert_ne!(world.only_journal().phase, Ps2RestorePhase::Published);
}

#[test]
fn an_in_place_edit_after_the_final_recheck_is_detected_and_kept() {
    // Another program edits the card in place right before publication. The
    // kernel holds its open back (our lease breaks), the restore stops with
    // nothing published, and the edit then lands on the untouched card.
    let world = World::new();
    let card = world.card.clone();
    let inode = fs::metadata(&card).unwrap().ino();
    let editor = std::cell::RefCell::new(None);
    let result = world.apply_hooked(&CLOSED, &|step| {
        if step == Ps2RestoreStep::BeforeRename {
            let card = card.clone();
            *editor.borrow_mut() = Some(std::thread::spawn(move || flip(&card, 12_345)));
            let needle = format!(":{inode} ");
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !fs::read_to_string("/proc/locks")
                .unwrap_or_default()
                .lines()
                .any(|line| line.contains("BREAKING") && line.contains(&needle))
            {
                assert!(
                    std::time::Instant::now() < deadline,
                    "the in-place edit never broke the publication lease"
                );
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        Ok(())
    });
    editor.take().unwrap().join().unwrap();
    assert_eq!(result.unwrap_err(), Ps2PsuRestoreError::CardInUse);
    let mut expected = world.original.clone();
    expected[12_345] ^= 0xff;
    assert_eq!(world.card_bytes(), expected);
    assert!(world.stray_temp_files().is_empty());
}

#[test]
fn without_leases_an_in_place_edit_is_caught_by_the_exchange_checks() {
    // Systems without lease support: the edit lands, and the post-exchange
    // identity/SHA-256 checks reverse publication and keep the edit.
    card_lease::LEASES_DISABLED.with(|disabled| disabled.set(true));
    let world = World::new();
    let card = world.card.clone();
    let result = world.apply_hooked(&CLOSED, &|step| {
        if step == Ps2RestoreStep::BeforeRename {
            flip(&card, 12_345);
        }
        Ok(())
    });
    card_lease::LEASES_DISABLED.with(|disabled| disabled.set(false));
    assert_eq!(result.unwrap_err(), Ps2PsuRestoreError::CardChanged);
    let mut expected = world.original.clone();
    expected[12_345] ^= 0xff;
    assert_eq!(world.card_bytes(), expected);
    assert!(world.stray_temp_files().is_empty());
}

#[test]
fn a_changed_psu_is_refused_at_the_final_recheck() {
    let world = World::new();
    let psu = world.psu.clone();
    let result = world.apply_hooked(&CLOSED, &|step| {
        if step == Ps2RestoreStep::AfterStaged {
            let mut bytes = fs::read(&psu).unwrap();
            bytes[3000] ^= 1;
            fs::write(&psu, bytes).unwrap();
        }
        Ok(())
    });
    assert_eq!(result.unwrap_err(), Ps2PsuRestoreError::SourceChanged);
    assert_eq!(world.card_bytes(), world.original);
}

// -------------------------------------------------- partial failure / rollback

#[test]
fn a_failure_after_publication_rolls_the_card_back_exactly() {
    let world = World::new();
    let result = world.apply_hooked(&CLOSED, &|step| fail_at(step, Ps2RestoreStep::AfterRename));
    assert!(matches!(result, Err(Ps2PsuRestoreError::Io(_))));
    assert_eq!(world.card_bytes(), world.original);
    assert_eq!(fs::read(&world.backup).unwrap(), world.original);
    assert!(world.stray_temp_files().is_empty());
    let journal = world.only_journal();
    assert_eq!(journal.phase, Ps2RestorePhase::RolledBack);
    assert!(
        journal
            .detail
            .unwrap()
            .contains("returned to its pre-restore content")
    );
}

#[test]
fn a_failed_rollback_is_reported_with_the_backup_and_the_journal() {
    let world = World::new();
    let result = world.apply_hooked(&CLOSED, &|step| {
        if matches!(
            step,
            Ps2RestoreStep::AfterRename | Ps2RestoreStep::BeforeRollbackWrite
        ) {
            Err(std::io::Error::other("injected"))
        } else {
            Ok(())
        }
    });
    let Err(Ps2PsuRestoreError::RollbackFailed {
        backup_path,
        journal_path,
        ..
    }) = result
    else {
        panic!("rollback failure must be reported");
    };
    assert_eq!(backup_path, world.backup);
    assert_eq!(fs::read(&backup_path).unwrap(), world.original);
    let journal = load_ps2_restore_journal(&journal_path.unwrap()).unwrap();
    assert_eq!(journal.phase, Ps2RestorePhase::RollbackFailed);
    assert!(journal.phase.needs_attention());
    // Not a success: the card still holds the restored image, and says so.
    assert_ne!(world.card_bytes(), world.original);
}

#[test]
fn a_backup_that_already_exists_is_never_overwritten() {
    let world = World::new();
    let plan = world.plan();
    fs::write(&world.backup, b"precious").unwrap();
    let result = apply_ps2_psu_restore_guarded(&plan, &CLOSED, &world.options());
    assert!(matches!(result, Err(Ps2PsuRestoreError::BackupExists(_))));
    assert_eq!(fs::read(&world.backup).unwrap(), b"precious");
    assert_eq!(world.card_bytes(), world.original);
}

// ------------------------------------------------------------------- restart

#[test]
fn restart_after_a_crash_before_publication_abandons_cleanly() {
    let world = World::new();
    let result = world.apply_hooked(&CLOSED, &|step| crash(step, Ps2RestoreStep::AfterStaged));
    assert!(result.is_err());
    // The "process died": a staged temp and a Staged journal remain.
    assert_eq!(world.stray_temp_files().len(), 1);
    let found = discover_ps2_restore_journals(&world.journals);
    assert_eq!(found.len(), 1);
    assert!(found[0].needs_recovery && !found[0].undo_available);
    assert_eq!(found[0].phase, Some(Ps2RestorePhase::Staged));

    let outcome = recover_ps2_psu_restore(&found[0].path, 5).unwrap();
    assert_eq!(outcome, Ps2RecoveryOutcome::AbandonedBeforePublication);
    assert_eq!(world.card_bytes(), world.original);
    assert!(world.stray_temp_files().is_empty());
    assert_eq!(fs::read(&world.backup).unwrap(), world.original);
    assert_eq!(world.only_journal().phase, Ps2RestorePhase::Abandoned);
    assert!(!discover_ps2_restore_journals(&world.journals)[0].needs_recovery);
}

#[test]
fn restart_after_a_crash_just_before_the_rename_finds_the_card_unpublished() {
    let world = World::new();
    let _ = world.apply_hooked(&CLOSED, &|step| crash(step, Ps2RestoreStep::BeforeRename));
    assert_eq!(world.only_journal().phase, Ps2RestorePhase::Publishing);
    let path = world.journal_files().remove(0);
    assert_eq!(
        recover_ps2_psu_restore(&path, 5).unwrap(),
        Ps2RecoveryOutcome::NotPublished
    );
    assert_eq!(world.card_bytes(), world.original);
    assert!(world.stray_temp_files().is_empty());
}

#[test]
fn restart_after_a_crash_just_after_the_rename_confirms_publication_and_keeps_undo() {
    let world = World::new();
    let _ = world.apply_hooked(&CLOSED, &|step| crash(step, Ps2RestoreStep::AfterRename));
    let journal = world.only_journal();
    assert_eq!(journal.phase, Ps2RestorePhase::Publishing);
    let post = journal.post_sha256.clone().unwrap();
    assert_eq!(sha256_hex(&world.card_bytes()), post);
    let path = world.journal_files().remove(0);
    assert_eq!(
        recover_ps2_psu_restore(&path, 5).unwrap(),
        Ps2RecoveryOutcome::ConfirmedPublished
    );
    assert!(world.stray_temp_files().is_empty());
    // Undo is available again and restores the original exactly.
    undo_ps2_psu_restore_guarded(&path, &CLOSED, 6).unwrap();
    assert_eq!(world.card_bytes(), world.original);
}

#[test]
fn restart_never_writes_when_the_card_is_in_neither_expected_state() {
    let world = World::new();
    let _ = world.apply_hooked(&CLOSED, &|step| crash(step, Ps2RestoreStep::BeforeRename));
    flip(&world.card, 777);
    let edited = world.card_bytes();
    let path = world.journal_files().remove(0);
    assert!(matches!(
        recover_ps2_psu_restore(&path, 5).unwrap(),
        Ps2RecoveryOutcome::NeedsAttention(_)
    ));
    assert_eq!(world.card_bytes(), edited);
    assert_eq!(world.only_journal().phase, Ps2RestorePhase::NeedsAttention);
    // And it stays that way: a second recovery changes nothing either.
    assert!(matches!(
        recover_ps2_psu_restore(&path, 6).unwrap(),
        Ps2RecoveryOutcome::NeedsAttention(_)
    ));
}

#[test]
fn restart_after_an_interrupted_undo_is_judged_from_the_card() {
    let world = World::new();
    let applied = world.apply().unwrap();
    let post = world.card_bytes();
    // Crash before the undo rename: card still the restored image.
    let _ = undo_with_hook(&applied.journal_path, &CLOSED, 7, &|step| {
        crash(step, Ps2RestoreStep::BeforeUndoRename)
    });
    assert_eq!(
        load_ps2_restore_journal(&applied.journal_path)
            .unwrap()
            .phase,
        Ps2RestorePhase::UndoIntent
    );
    assert_eq!(world.card_bytes(), post);
    assert_eq!(
        world.stray_temp_files().len(),
        1,
        "the crash left the staged original"
    );
    assert_eq!(
        recover_ps2_psu_restore(&applied.journal_path, 8).unwrap(),
        Ps2RecoveryOutcome::UndoNotApplied
    );
    assert!(world.stray_temp_files().is_empty());
    // Crash after the undo rename: card already the original.
    let _ = undo_with_hook(&applied.journal_path, &CLOSED, 9, &|step| {
        crash(step, Ps2RestoreStep::AfterUndoRename)
    });
    assert_eq!(world.card_bytes(), world.original);
    assert_eq!(
        recover_ps2_psu_restore(&applied.journal_path, 10).unwrap(),
        Ps2RecoveryOutcome::UndoCompleted
    );
    assert!(
        world.stray_temp_files().is_empty(),
        "the displaced applied card is cleaned"
    );
}

// ---------------------------------------------------------------------- undo

#[test]
fn external_changes_before_undo_are_refused_and_nothing_is_overwritten() {
    let world = World::new();
    let applied = world.apply().unwrap();
    flip(&world.card, 4242);
    let edited = world.card_bytes();
    assert_eq!(
        undo_ps2_psu_restore_guarded(&applied.journal_path, &CLOSED, 2).unwrap_err(),
        Ps2PsuRestoreError::StaleUndo
    );
    assert_eq!(world.card_bytes(), edited);
    assert_eq!(fs::read(&world.backup).unwrap(), world.original);
}

#[test]
fn undo_is_bound_to_the_applied_card_not_merely_to_its_bytes() {
    let world = World::new();
    let applied = world.apply().unwrap();
    // A different file with byte-identical content replaces the applied card.
    let post = world.card_bytes();
    let swap = world.dir.path().join("swap.tmp");
    fs::write(&swap, &post).unwrap();
    fs::rename(&swap, &world.card).unwrap();
    assert_eq!(
        undo_ps2_psu_restore_guarded(&applied.journal_path, &CLOSED, 2).unwrap_err(),
        Ps2PsuRestoreError::StaleUndo
    );
    assert_eq!(world.card_bytes(), post);
}

#[test]
fn undo_refuses_when_the_backup_was_tampered_with() {
    let world = World::new();
    let applied = world.apply().unwrap();
    let post = world.card_bytes();
    flip(&world.backup, 10);
    assert_eq!(
        undo_ps2_psu_restore_guarded(&applied.journal_path, &CLOSED, 2).unwrap_err(),
        Ps2PsuRestoreError::BackupVerificationFailed
    );
    assert_eq!(world.card_bytes(), post);
}

#[test]
fn a_second_undo_is_refused() {
    let world = World::new();
    let applied = world.apply().unwrap();
    undo_ps2_psu_restore_guarded(&applied.journal_path, &CLOSED, 2).unwrap();
    assert_eq!(
        undo_ps2_psu_restore_guarded(&applied.journal_path, &CLOSED, 3).unwrap_err(),
        Ps2PsuRestoreError::StaleUndo
    );
    assert_eq!(world.card_bytes(), world.original);
}

// ------------------------------------------------------------------- journal

#[test]
fn corrupt_journals_are_typed_errors_and_never_touch_the_card() {
    let world = World::new();
    let applied = world.apply().unwrap();
    let good = fs::read(&applied.journal_path).unwrap();
    let post = world.card_bytes();
    let mut flipped = good.clone();
    let last = flipped.len() - 5;
    flipped[last] ^= 1;
    let variants: Vec<(&str, Vec<u8>)> = vec![
        ("truncated", good[..good.len() / 2].to_vec()),
        ("flipped body byte", flipped),
        ("garbage", b"not a journal at all".to_vec()),
        ("empty", Vec::new()),
        (
            "header only",
            good[..good.iter().position(|b| *b == b'\n').unwrap()].to_vec(),
        ),
    ];
    for (label, bytes) in variants {
        fs::write(&applied.journal_path, &bytes).unwrap();
        assert!(
            matches!(
                load_ps2_restore_journal(&applied.journal_path),
                Err(Ps2PsuRestoreError::JournalCorrupt(_))
            ),
            "{label}"
        );
        assert!(
            matches!(
                undo_ps2_psu_restore_guarded(&applied.journal_path, &CLOSED, 2),
                Err(Ps2PsuRestoreError::JournalCorrupt(_))
            ),
            "{label}"
        );
        assert!(
            matches!(
                recover_ps2_psu_restore(&applied.journal_path, 2),
                Err(Ps2PsuRestoreError::JournalCorrupt(_))
            ),
            "{label}"
        );
        let found = discover_ps2_restore_journals(&world.journals);
        assert!(
            found[0].error.is_some() && found[0].needs_attention,
            "{label}"
        );
        assert_eq!(world.card_bytes(), post, "{label}");
    }
    // The checksum covers real content: restoring the bytes makes it valid again.
    fs::write(&applied.journal_path, &good).unwrap();
    assert!(load_ps2_restore_journal(&applied.journal_path).is_ok());
}

#[test]
fn journals_must_live_in_a_real_directory() {
    let world = World::new();
    let plan = world.plan();
    let link = world.dir.path().join("link");
    std::os::unix::fs::symlink(&world.journals, &link).unwrap();
    for dir in [
        link,
        PathBuf::from("relative/dir"),
        world.dir.path().join("missing"),
    ] {
        let options = Ps2RestoreGuardOptions {
            journal_dir: dir,
            unix_seconds: 1,
        };
        assert!(apply_ps2_psu_restore_guarded(&plan, &CLOSED, &options).is_err());
    }
    assert_eq!(world.card_bytes(), world.original);
    assert!(!world.backup.exists());
}

// ---------------------------------------------------------------- round trip

#[test]
fn a_verified_round_trip_restores_and_undoes_exactly_and_keeps_the_card_mode() {
    let world = World::new();
    fs::set_permissions(&world.card, fs::Permissions::from_mode(0o600)).unwrap();
    let applied = world.apply().unwrap();
    let journal = load_ps2_restore_journal(&applied.journal_path).unwrap();
    assert_eq!(journal.phase, Ps2RestorePhase::Published);
    assert_eq!(
        journal.history.iter().map(|(p, _)| *p).collect::<Vec<_>>(),
        [
            Ps2RestorePhase::Intent,
            Ps2RestorePhase::BackupVerified,
            Ps2RestorePhase::BackupVerified,
            Ps2RestorePhase::Staged,
            Ps2RestorePhase::Publishing,
            Ps2RestorePhase::Published,
        ]
    );
    assert_eq!(fs::read(&world.backup).unwrap(), world.original);
    assert_eq!(
        sha256_hex(&world.card_bytes()),
        applied.result.post_restore_card_sha256
    );
    assert_eq!(world.card_bytes().len(), world.original.len());
    assert_eq!(
        fs::metadata(&world.card).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let after = inspect_memory_card(&world.card).unwrap();
    assert_eq!(after.health, MemoryCardHealth::Healthy);
    assert!(world.stray_temp_files().is_empty());
    assert!(discover_ps2_restore_journals(&world.journals)[0].undo_available);

    undo_ps2_psu_restore_guarded(&applied.journal_path, &CLOSED, 2).unwrap();
    assert_eq!(world.card_bytes(), world.original);
    assert_eq!(
        fs::metadata(&world.card).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        load_ps2_restore_journal(&applied.journal_path)
            .unwrap()
            .phase,
        Ps2RestorePhase::Undone
    );
    assert_eq!(
        fs::read(&world.backup).unwrap(),
        world.original,
        "backup is retained"
    );
}

#[test]
fn restoring_a_new_save_preserves_every_unrelated_save_and_cluster() {
    let world = World::new();
    // A PSU for a different save name: the existing save is unrelated.
    let mut psu = fs::read(&world.psu).unwrap();
    psu[0x40..0x40 + 16].copy_from_slice(b"BASLUS-00002NEWS");
    fs::write(&world.psu, &psu).unwrap();
    let card = inspect_memory_card(&world.card).unwrap();
    let plan = plan_ps2_psu_restore(&card, &world.psu, &world.backup, false).unwrap();
    assert!(!plan.existing_save);
    apply_ps2_psu_restore_guarded(&plan, &CLOSED, &world.options()).unwrap();

    let after = inspect_memory_card(&world.card).unwrap();
    let saves = &after.ps2_inventory.as_ref().unwrap().save_directories;
    assert_eq!(saves.len(), 2, "the original save must still be there");
    let before_inventory = card.ps2_inventory.as_ref().unwrap();
    let kept = &before_inventory.save_directories[0];
    let now = fs::read(&world.card).unwrap();
    let alloc = card.ps2_geometry.as_ref().unwrap().alloc_offset as usize;
    // Existing save: directory cluster and file clusters are byte-identical.
    for cluster in std::iter::once(&kept.chain_health.clusters)
        .chain(kept.files.iter().map(|f| &f.chain_health.clusters))
        .flatten()
    {
        let start = (alloc + *cluster as usize) * CLUSTER;
        assert_eq!(
            now[start..start + CLUSTER],
            world.original[start..start + CLUSTER],
            "cluster {cluster} of the unrelated save changed"
        );
    }
    // Only the FAT, the root directory and newly allocated clusters changed.
    let occupied: HashSet<usize> = [0usize, 2, 3, 4, 9].into_iter().collect();
    for index in 0..now.len() / CLUSTER {
        if now[index * CLUSTER..(index + 1) * CLUSTER]
            != world.original[index * CLUSTER..(index + 1) * CLUSTER]
        {
            let fat_or_root = index == 8 || index == alloc || index == alloc + 9;
            let fresh = index > alloc && !occupied.contains(&(index - alloc));
            assert!(fat_or_root || fresh, "unexpected change in cluster {index}");
        }
    }
    assert_eq!(now.len(), world.original.len());
    // Header/superblock bytes are untouched.
    assert_eq!(now[..0x200], world.original[..0x200]);
}

// ----------------------------------------------------- ECC / spare invariants

#[test]
fn cards_with_spare_ecc_bytes_are_refused_not_written_with_stale_ecc() {
    // A healthy 528-byte-page card and a PSU exported from the data-only fixture.
    let source = World::new();
    let dir = tempfile::tempdir().unwrap();
    let card_path = dir.path().join("ecc.ps2");
    fs::write(&card_path, ps2_fixture(PS2_PHYSICAL_PAGE_BYTES)).unwrap();
    let card = inspect_memory_card(&card_path).unwrap();
    assert_eq!(
        card.ps2_geometry.as_ref().unwrap().representation,
        Ps2PageRepresentation::RawWithSpare
    );
    let backup = dir.path().join("b.card");
    let error = plan_ps2_psu_restore(&card, &source.psu, &backup, true).unwrap_err();
    assert!(
        matches!(error, Ps2PsuRestoreError::UnsupportedRepresentation(_)),
        "{error:?}"
    );
    assert!(!backup.exists());
    assert_eq!(
        fs::read(&card_path).unwrap(),
        ps2_fixture(PS2_PHYSICAL_PAGE_BYTES)
    );
}

#[test]
fn only_a_data_only_geometry_passes_the_representation_gate() {
    let world = World::new();
    let mut geometry = world.plan().geometry.clone();
    assert!(restore_require_data_only_pages(&geometry).is_ok());
    for mutate in [
        (|g: &mut Ps2Geometry| g.representation = Ps2PageRepresentation::RawWithSpare)
            as fn(&mut Ps2Geometry),
        |g| g.representation = Ps2PageRepresentation::Unknown,
        |g| g.spare_bytes = 16,
        |g| g.page_stride_bytes = 528,
    ] {
        let mut changed = geometry.clone();
        mutate(&mut changed);
        assert!(matches!(
            restore_require_data_only_pages(&changed),
            Err(Ps2PsuRestoreError::UnsupportedRepresentation(_))
        ));
    }
    geometry.representation = Ps2PageRepresentation::RawDataOnly;
    assert!(restore_require_data_only_pages(&geometry).is_ok());
}

#[test]
fn the_writer_does_not_touch_spare_bytes_which_is_why_ecc_cards_are_refused() {
    // Documents the hazard behind the refusal: the pure page writer updates only
    // the 512 data bytes of each page, so on a 528-byte-stride image the spare
    // (ECC) bytes of every rewritten page would stay stale.
    let mut card = ps2_fixture(PS2_PHYSICAL_PAGE_BYTES);
    for page in 0..card.len() / PS2_PHYSICAL_PAGE_BYTES {
        card[page * PS2_PHYSICAL_PAGE_BYTES + PS2_PAGE_DATA_BYTES
            ..(page + 1) * PS2_PHYSICAL_PAGE_BYTES]
            .fill(0xA5);
    }
    let geometry = {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.ps2");
        fs::write(&path, &card).unwrap();
        inspect_memory_card(&path).unwrap().ps2_geometry.unwrap()
    };
    let mut written = card.clone();
    restore_write_logical_cluster(&mut written, &geometry, 41, &vec![0x11; CLUSTER]).unwrap();
    let changed_data = card != written;
    assert!(changed_data);
    for page in 0..written.len() / PS2_PHYSICAL_PAGE_BYTES {
        let spare = page * PS2_PHYSICAL_PAGE_BYTES + PS2_PAGE_DATA_BYTES;
        assert_eq!(
            written[spare..spare + PS2_SPARE_BYTES],
            [0xA5; PS2_SPARE_BYTES]
        );
    }
}

// ----------------------------------------------------------------- detector

fn fake_proc(entries: &[(&str, &str, &str, Option<&Path>)]) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    for (pid, comm, cmdline, fd_target) in entries {
        let dir = root.path().join(pid);
        fs::create_dir_all(dir.join("fd")).unwrap();
        fs::write(dir.join("comm"), comm).unwrap();
        fs::write(dir.join("cmdline"), cmdline.replace(' ', "\0")).unwrap();
        fs::write(dir.join("cgroup"), "0::/user.slice/user-1000.slice\n").unwrap();
        if let Some(target) = fd_target {
            std::os::unix::fs::symlink(target, dir.join("fd/7")).unwrap();
        }
    }
    root
}

fn observe(root: &Path, card: &Path) -> EmulatorQuiescence {
    ProcScanQuiescence::with_root(root.to_path_buf()).observe(&ps2_card_binding(card, "SAVE"))
}

#[test]
fn the_proc_detector_distinguishes_closed_running_and_unknown() {
    let world = World::new();
    let other = world.dir.path().join("other.bin");
    // Nothing relevant running.
    let quiet = fake_proc(&[
        ("100", "bash", "bash -l", None),
        ("101", "firefox", "firefox", Some(&other)),
    ]);
    assert_eq!(
        observe(quiet.path(), &world.card),
        EmulatorQuiescence::Closed
    );
    // Emulator by name (comm and command line, any case, Flatpak style too).
    for (comm, cmdline) in [
        ("pcsx2-qt", "/opt/pcsx2-qt"),
        ("PCSX2", "x"),
        ("bwrap", "flatpak\0run\0net.pcsx2.PCSX2\0"),
        ("AetherSX2", "x"),
    ] {
        let running = fake_proc(&[("200", comm, cmdline, None)]);
        assert_eq!(
            observe(running.path(), &world.card),
            EmulatorQuiescence::Running,
            "{comm}"
        );
    }
    // Any process holding this card open, whatever its name: refused, and
    // reported as the card being in use, not as the emulator running.
    let holder = fake_proc(&[("300", "someapp", "someapp", Some(&world.card))]);
    assert_eq!(
        observe(holder.path(), &world.card),
        EmulatorQuiescence::CardInUse
    );
    // Unreadable or missing /proc: cannot say.
    assert_eq!(
        observe(&world.dir.path().join("no-proc"), &world.card),
        EmulatorQuiescence::Unknown
    );
}

#[test]
fn an_unreadable_process_of_our_own_user_makes_the_state_unknown() {
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        return; // permissions do not constrain root
    }
    let world = World::new();
    let proc = fake_proc(&[("400", "bash", "bash", None)]);
    let fd = proc.path().join("400/fd");
    fs::set_permissions(&fd, fs::Permissions::from_mode(0o000)).unwrap();
    assert_eq!(
        ProcScanQuiescence::with_root(proc.path().to_path_buf())
            .observe(&ps2_card_binding(&world.card, "SAVE")),
        EmulatorQuiescence::Unknown
    );
    fs::set_permissions(&fd, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn the_detector_drives_a_real_refusal_end_to_end() {
    let world = World::new();
    let plan = world.plan();
    let running = fake_proc(&[("500", "pcsx2-qt", "pcsx2-qt", None)]);
    let result = apply_ps2_psu_restore_guarded(
        &plan,
        &ProcScanQuiescence::with_root(running.path().to_path_buf()),
        &world.options(),
    );
    assert_eq!(result.unwrap_err(), Ps2PsuRestoreError::EmulatorRunning);
    let quiet = fake_proc(&[("501", "bash", "bash", None)]);
    apply_ps2_psu_restore_guarded(
        &plan,
        &ProcScanQuiescence::with_root(quiet.path().to_path_buf()),
        &world.options(),
    )
    .unwrap();
}

#[test]
fn hooks_observe_every_phase_in_order() {
    let world = World::new();
    let seen = RefCell::new(Vec::new());
    world
        .apply_hooked(&CLOSED, &|step| {
            seen.borrow_mut().push(step);
            Ok(())
        })
        .unwrap();
    assert_eq!(
        *seen.borrow(),
        [
            Ps2RestoreStep::AfterIntent,
            Ps2RestoreStep::BeforeBackupCreate,
            Ps2RestoreStep::AfterBackup,
            Ps2RestoreStep::BeforeStageCreate,
            Ps2RestoreStep::AfterStaged,
            Ps2RestoreStep::BeforeRename,
            Ps2RestoreStep::AfterRename,
        ]
    );
}

#[test]
fn an_undo_target_replaced_at_the_last_instant_is_swapped_back_untouched() {
    let world = World::new();
    let applied = world.apply().unwrap();
    let card = world.card.clone();
    let swap = world.dir.path().join("late.tmp");
    let mut late = world.card_bytes();
    late[2000] ^= 0x55;
    let wanted = late.clone();
    let result = undo_with_hook(&applied.journal_path, &CLOSED, 2, &|step| {
        if step == Ps2RestoreStep::BeforeUndoRename {
            fs::write(&swap, &late).unwrap();
            fs::rename(&swap, &card).unwrap();
        }
        Ok(())
    });
    assert_eq!(result.unwrap_err(), Ps2PsuRestoreError::StaleUndo);
    assert_eq!(
        world.card_bytes(),
        wanted,
        "the late replacement must survive"
    );
    assert!(world.stray_temp_files().is_empty());
    assert_eq!(
        load_ps2_restore_journal(&applied.journal_path)
            .unwrap()
            .phase,
        Ps2RestorePhase::Published,
        "nothing changed, so the (now stale) undo is simply refused"
    );
}

#[path = "lease_regressions.rs"]
mod lease_regressions;
#[path = "review_regressions.rs"]
mod review_regressions;

/// Found live 2026-12-05: another session's Game Boy game in RetroArch made
/// a PCSX2 memory-card change refuse. For a PlayStation card, a RetroArch
/// seen in full with only other machines' cores loaded is not counted;
/// everything short of that proof still is.
#[test]
fn a_retroarch_playing_another_machine_does_not_stop_a_playstation_card_change() {
    use super::proc_scan::RETROARCH_FOR_PLAYSTATION_CARDS;
    let world = World::new();
    let map = |core: &str| {
        format!(
            "7f00-7f10 r-xp 00000000 08:01 1 /usr/bin/retroarch\n\
             7f20-7f30 r-xp 00000000 08:01 2 /home/a b/cores/{core}_libretro.so\n"
        )
    };
    let retroarch = |maps: Option<String>, with_exe: bool| {
        let root = fake_proc(&[(
            "200",
            "retroarch",
            "/usr/bin/retroarch -L /cores/gambatte_libretro.so game.gb",
            None,
        )]);
        let dir = root.path().join("200");
        if with_exe {
            std::os::unix::fs::symlink("/usr/bin/retroarch", dir.join("exe")).unwrap();
        }
        if let Some(maps) = maps {
            fs::write(dir.join("maps"), maps).unwrap();
        }
        root
    };
    let ask = |root: &Path, emulator: &str| {
        let mut binding = ps2_card_binding(&world.card, "SAVE");
        binding.emulator = emulator.into();
        ProcScanQuiescence::with_root(root.to_path_buf()).observe(&binding)
    };
    let card = RETROARCH_FOR_PLAYSTATION_CARDS;

    // A Game Boy core is loaded, and everything about the process is seen.
    let game_boy = retroarch(Some(map("gambatte")), true);
    assert_eq!(ask(game_boy.path(), card), EmulatorQuiescence::Closed);
    // The same process still counts for RetroArch's own saves.
    assert_eq!(
        ask(game_boy.path(), "retroarch"),
        EmulatorQuiescence::Running
    );

    // Started with a Game Boy core, but a PlayStation core is loaded now.
    for core in [
        "pcsx2",
        "pcsx_rearmed",
        "mednafen_psx_hw",
        "swanstation",
        "play",
    ] {
        let playstation = retroarch(Some(map(core)), true);
        assert_eq!(
            ask(playstation.path(), card),
            EmulatorQuiescence::Running,
            "{core}"
        );
    }
    // A core this list does not know (a PlayStation core by another name).
    let unknown = retroarch(Some(map("rustation")), true);
    assert_eq!(ask(unknown.path(), card), EmulatorQuiescence::Running);
    // Two cores mapped, one of them unknown.
    let both = retroarch(Some(map("gambatte") + &map("rustation")), true);
    assert_eq!(ask(both.path(), card), EmulatorQuiescence::Running);
    // No core loaded (the menu), no memory map, or no program file to see.
    let menu = retroarch(
        Some("7f00-7f10 r-xp 00000000 08:01 1 /usr/bin/retroarch\n".into()),
        true,
    );
    assert_eq!(ask(menu.path(), card), EmulatorQuiescence::Running);
    let no_map = retroarch(None, true);
    assert_eq!(ask(no_map.path(), card), EmulatorQuiescence::Running);
    let no_exe = retroarch(Some(map("gambatte")), false);
    assert_eq!(ask(no_exe.path(), card), EmulatorQuiescence::Running);

    // A program holding the card itself is never cleared by this.
    let holder = fake_proc(&[(
        "201",
        "retroarch",
        "/usr/bin/retroarch -L /cores/gambatte_libretro.so game.gb",
        Some(&world.card),
    )]);
    let dir = holder.path().join("201");
    std::os::unix::fs::symlink("/usr/bin/retroarch", dir.join("exe")).unwrap();
    fs::write(dir.join("maps"), map("gambatte")).unwrap();
    assert_eq!(ask(holder.path(), card), EmulatorQuiescence::CardInUse);
}

/// Found by MERCURY 2026-12-05 (code reading): an emulator the scan has no
/// identity for was looked for as PCSX2, so it read "closed" while running
/// with the file loaded and shut. It can never be called closed.
#[test]
fn an_emulator_the_scan_does_not_know_is_never_called_closed() {
    let world = World::new();
    let ask = |root: &Path, emulator: &str| {
        let mut binding = ps2_card_binding(&world.card, "SAVE");
        binding.emulator = emulator.into();
        ProcScanQuiescence::with_root(root.to_path_buf()).observe(&binding)
    };
    // The emulator runs, does not hold the file, and is not PCSX2.
    let running = fake_proc(&[("300", "cap32", "/usr/bin/cap32 disk.dsk", None)]);
    // (Caprice32, Amiberry and Atari800 were in this list until they got
    // measured identities of their own: see the test below.)
    for unknown in ["fs-uae-not-listed-here", "something new", ""] {
        assert_eq!(
            ask(running.path(), unknown),
            EmulatorQuiescence::Unknown,
            "{unknown:?}"
        );
    }
    // The known labels still answer for themselves.
    for known in ["pcsx2", "PCSX2", "retroarch", "duckstation", "vice"] {
        assert_eq!(
            ask(running.path(), known),
            EmulatorQuiescence::Closed,
            "{known}"
        );
    }
}

/// Flycast holds Dreamcast VMU cards open: native, AppImage and Flatpak
/// launches are all recognised as Flycast and as nothing else.
#[test]
fn flycast_is_recognised_native_appimage_and_flatpak_and_nothing_else_is() {
    let world = World::new();
    let ask = |root: &Path, emulator: &str| {
        let mut binding = ps2_card_binding(&world.card, "SAVE");
        binding.emulator = emulator.into();
        ProcScanQuiescence::with_root(root.to_path_buf()).observe(&binding)
    };
    for (comm, cmdline) in [
        ("flycast", "/usr/bin/flycast /games/game.chd"),
        ("Flycast-x86_64", "/home/p/Flycast-x86_64.AppImage"),
        ("bwrap", "flatpak run org.flycast.Flycast"),
    ] {
        let running = fake_proc(&[("400", comm, cmdline, None)]);
        assert_eq!(
            ask(running.path(), "flycast"),
            EmulatorQuiescence::Running,
            "{comm} {cmdline}"
        );
        for other in ["duckstation", "pcsx2", "rpcs3"] {
            assert_eq!(ask(running.path(), other), EmulatorQuiescence::Closed);
        }
    }
    let quiet = fake_proc(&[("401", "bash", "bash -l", None)]);
    assert_eq!(ask(quiet.path(), "flycast"), EmulatorQuiescence::Closed);
}

/// Owner instruction on process identity (2026-12-05): measured identities
/// for the emulators that write a kept disk in place, on the same mechanism.
/// Each name below was read from a running instance (`comm`, first argument
/// and executable); the FUSE-mounted AppImage path is by reading, not
/// measured.
#[test]
fn the_computer_emulators_are_recognised_by_their_measured_names_and_by_nothing_else() {
    let world = World::new();
    let ask = |root: &Path, emulator: &str| {
        let mut binding = ps2_card_binding(&world.card, "SAVE");
        binding.emulator = emulator.into();
        ProcScanQuiescence::with_root(root.to_path_buf()).observe(&binding)
    };
    // Running without the kept disk open (the disk is not inserted): still
    // "running", for the emulator asked about and for no other.
    for (label, comm, cmdline) in [
        ("Amiberry", "amiberry", "/usr/bin/amiberry"),
        ("Amiberry", "amiberry", "amiberry"),
        (
            "Amiberry",
            "Amiberry-8.5.0-",
            "/home/p/Amiberry-8.5.0-x86_64.AppImage",
        ),
        ("Atari800", "atari800", "/usr/bin/atari800 disk.atr"),
        (
            "Atari800",
            "Atari800-7.2.1-",
            "/home/p/Atari800-7.2.1-x86_64.AppImage",
        ),
        ("Caprice32", "cap32", "/usr/bin/cap32 disk.dsk"),
        ("beebjit", "beebjit", "/usr/local/bin/beebjit -0 disk.ssd"),
        ("DOSBox", "dosbox", "/usr/bin/dosbox -conf dosbox.conf"),
    ] {
        let running = fake_proc(&[("300", comm, cmdline, None)]);
        assert_eq!(
            ask(running.path(), label),
            EmulatorQuiescence::Running,
            "{label} as {comm}"
        );
        for other in ["Amiberry", "Atari800", "Caprice32", "DOSBox", "beebjit"] {
            if other != label {
                assert_eq!(
                    ask(running.path(), other),
                    EmulatorQuiescence::Closed,
                    "{other} while {comm} runs"
                );
            }
        }
    }
    // The Amiberry AppImage's emulator process: called `AppRun`, started as
    // `…/AppRun`, executable `…/usr/bin/amiberry` (measured extracted; the
    // mounted form `/tmp/.mount_*/usr/bin/amiberry` by reading).
    for exe in [
        "/home/p/tmp/appimage_extracted_5c32/usr/bin/amiberry",
        "/tmp/.mount_AmiberXYZ/usr/bin/amiberry",
    ] {
        let app = fake_proc(&[("301", "AppRun", "/x/AppRun", None)]);
        std::os::unix::fs::symlink(exe, app.path().join("301/exe")).unwrap();
        assert_eq!(
            ask(app.path(), "Amiberry"),
            EmulatorQuiescence::Running,
            "{exe}"
        );
        // Another AppImage's `AppRun` is not Amiberry, and `AppRun` alone
        // is nobody.
        assert_eq!(ask(app.path(), "Atari800"), EmulatorQuiescence::Closed);
    }
    let some_app = fake_proc(&[("302", "AppRun", "/x/AppRun", None)]);
    std::os::unix::fs::symlink(
        "/tmp/.mount_x/usr/bin/other",
        some_app.path().join("302/exe"),
    )
    .unwrap();
    assert_eq!(ask(some_app.path(), "Amiberry"), EmulatorQuiescence::Closed);
    // The Flathub build of Amiberry, by its launcher's arguments.
    let flatpak = fake_proc(&[(
        "303",
        "bwrap",
        "flatpak run com.blitterstudio.amiberry",
        None,
    )]);
    assert_eq!(ask(flatpak.path(), "Amiberry"), EmulatorQuiescence::Running);
    // Atari800 and Caprice32 have no Flatpak: no id of theirs matches a
    // launcher, an empty argument or anything else.
    let unrelated = fake_proc(&[("304", "bwrap", "flatpak run org.example.Other", None)]);
    for label in ["Atari800", "Caprice32"] {
        assert_eq!(ask(unrelated.path(), label), EmulatorQuiescence::Closed);
    }
    // Nothing of theirs running at all: closed.
    let quiet = fake_proc(&[("305", "bash", "bash -l", None)]);
    for label in ["Amiberry", "Atari800", "Caprice32", "DOSBox"] {
        assert_eq!(
            ask(quiet.path(), label),
            EmulatorQuiescence::Closed,
            "{label}"
        );
    }
}

/// An emulator that has no Flatpak (Atari800, Caprice32) carries an id that
/// nothing can contain: an unrelated `flatpak run`, or a launcher with an
/// empty argument, is never taken for it.
#[test]
fn an_emulator_without_a_flatpak_is_not_matched_by_an_unrelated_flatpak_run() {
    let world = World::new();
    let unrelated = fake_proc(&[
        ("310", "bwrap", "flatpak run org.example.Other", None),
        (
            "311",
            "flatpak",
            "flatpak run  com.blitterstudio.amiberry",
            None,
        ),
        ("312", "bwrap", "bwrap --args 41 -- other", None),
    ]);
    for label in ["Atari800", "Caprice32"] {
        let mut binding = ps2_card_binding(&world.card, "SAVE");
        binding.emulator = label.into();
        assert_eq!(
            ProcScanQuiescence::with_root(unrelated.path().to_path_buf()).observe(&binding),
            EmulatorQuiescence::Closed,
            "{label}"
        );
    }
}

// ------------------------------------------------- emulator-only running check

fn emulator_state(root: &Path, emulator: &str, ignore: &dyn Fn(u32) -> bool) -> EmulatorQuiescence {
    ProcScanQuiescence::with_root(root.to_path_buf())
        .report_emulator(emulator, ignore)
        .state
}

/// All three answers, with no file anywhere: a running emulator by name, by
/// Flatpak launch and by app scope is Running; only other programs is Closed.
#[test]
fn emulator_only_check_answers_running_and_closed_without_a_file() {
    let quiet = fake_proc(&[("4100", "bash", "/bin/bash", None)]);
    assert_eq!(
        emulator_state(quiet.path(), "retroarch", &|_| false),
        EmulatorQuiescence::Closed
    );
    assert_eq!(
        emulator_state(quiet.path(), "pcsx2", &|_| false),
        EmulatorQuiescence::Closed
    );

    let named = fake_proc(&[
        ("4100", "bash", "/bin/bash", None),
        (
            "4200",
            "retroarch",
            "/usr/bin/retroarch -L core.so game.cue",
            None,
        ),
    ]);
    assert_eq!(
        emulator_state(named.path(), "retroarch", &|_| false),
        EmulatorQuiescence::Running
    );
    // Another emulator's process says nothing about this one.
    assert_eq!(
        emulator_state(named.path(), "pcsx2", &|_| false),
        EmulatorQuiescence::Closed
    );

    let flatpak = fake_proc(&[(
        "4300",
        "bwrap",
        "/usr/bin/bwrap --args 40 net.pcsx2.PCSX2",
        None,
    )]);
    assert_eq!(
        emulator_state(flatpak.path(), "pcsx2", &|_| false),
        EmulatorQuiescence::Running
    );

    let scoped = fake_proc(&[("4400", "main", "/app/bin/main", None)]);
    fs::write(
        scoped.path().join("4400/cgroup"),
        "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-flatpak-org.libretro.RetroArch-1234.scope\n",
    )
    .unwrap();
    assert_eq!(
        emulator_state(scoped.path(), "retroarch", &|_| false),
        EmulatorQuiescence::Running
    );
}

/// A process whose name, command line or cgroup cannot be read could be the
/// emulator: Unknown, never Closed. Unreadable descriptors alone (root's
/// processes, whose names are readable) do not make it Unknown. Neither does
/// a file: there is none to look at. An emulator with no identity here, or
/// an unreadable process list, is Unknown.
#[test]
fn emulator_only_check_is_unknown_only_when_identity_cannot_be_read() {
    use std::os::unix::fs::PermissionsExt;
    let unreadable =
        |path: &Path| fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
    let readable_after =
        |path: &Path| fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    // A test run as root reads everything; the refusals cannot be shown then.
    let probe = tempfile::NamedTempFile::new().unwrap();
    unreadable(probe.path());
    if fs::read(probe.path()).is_ok() {
        return;
    }

    let root_owned = fake_proc(&[("4500", "systemd", "/sbin/init", None)]);
    unreadable(&root_owned.path().join("4500/fd"));
    assert_eq!(
        emulator_state(root_owned.path(), "retroarch", &|_| false),
        EmulatorQuiescence::Closed
    );
    readable_after(&root_owned.path().join("4500/fd"));

    for leaf in ["comm", "cmdline", "cgroup"] {
        let proc = fake_proc(&[("4600", "worker", "/usr/bin/worker", None)]);
        unreadable(&proc.path().join("4600").join(leaf));
        assert_eq!(
            emulator_state(proc.path(), "retroarch", &|_| false),
            EmulatorQuiescence::Unknown,
            "{leaf} unreadable"
        );
        // Unknown never lets a write through.
        assert_ne!(
            crate::emulator_update::QuiescenceEvidence::from(emulator_state(
                proc.path(),
                "retroarch",
                &|_| false
            )),
            crate::emulator_update::QuiescenceEvidence::Stopped
        );
    }

    let quiet = fake_proc(&[("4700", "bash", "/bin/bash", None)]);
    assert_eq!(
        emulator_state(quiet.path(), "no-such-emulator", &|_| false),
        EmulatorQuiescence::Unknown
    );
    assert_eq!(
        emulator_state(&quiet.path().join("missing"), "retroarch", &|_| false),
        EmulatorQuiescence::Unknown
    );
}

/// A RetroArch the caller proved its own (Cheat Finder's session) does not
/// count; any other RetroArch still does. The conversion keeps the meaning.
#[test]
fn emulator_only_check_drops_only_the_processes_the_caller_proved_its_own() {
    use crate::emulator_update::QuiescenceEvidence;
    let own = fake_proc(&[(
        "4800",
        "retroarch",
        "/usr/bin/retroarch --appendconfig session.cfg",
        None,
    )]);
    assert_eq!(
        emulator_state(own.path(), "retroarch", &|pid| pid == 4800),
        EmulatorQuiescence::Closed
    );
    let both = fake_proc(&[
        (
            "4800",
            "retroarch",
            "/usr/bin/retroarch --appendconfig session.cfg",
            None,
        ),
        ("4900", "retroarch", "/usr/bin/retroarch", None),
    ]);
    assert_eq!(
        emulator_state(both.path(), "retroarch", &|pid| pid == 4800),
        EmulatorQuiescence::Running
    );

    assert_eq!(
        QuiescenceEvidence::from(EmulatorQuiescence::Closed),
        QuiescenceEvidence::Stopped
    );
    assert_eq!(
        QuiescenceEvidence::from(EmulatorQuiescence::Running),
        QuiescenceEvidence::Running
    );
    assert_eq!(
        QuiescenceEvidence::from(EmulatorQuiescence::CardInUse),
        QuiescenceEvidence::Running
    );
    assert_eq!(
        QuiescenceEvidence::from(EmulatorQuiescence::Unknown),
        QuiescenceEvidence::Unknown
    );
}

/// A process listed and then gone before it could be read (it exited during
/// the scan) is not there: Closed, not Unknown, so a busy machine does not
/// refuse at random. Simulated by a listing entry that no longer resolves.
#[test]
fn emulator_only_check_counts_a_process_that_exits_during_the_scan_as_gone() {
    let proc = fake_proc(&[("5000", "bash", "/bin/bash", None)]);
    std::os::unix::fs::symlink(proc.path().join("gone-5001"), proc.path().join("5001")).unwrap();
    assert_eq!(
        emulator_state(proc.path(), "retroarch", &|_| false),
        EmulatorQuiescence::Closed
    );
}

/// Running names the program and process; Unknown says what could not be
/// read; Closed says nothing. A word in an editor's command line is not
/// the emulator.
#[test]
fn emulator_only_check_explains_running_and_unknown_in_plain_words() {
    let editor = fake_proc(&[("5100", "vim", "/usr/bin/vim retroarch.cfg", None)]);
    let check = ProcScanQuiescence::with_root(editor.path().to_path_buf())
        .running_check("retroarch", &|_| false);
    assert_eq!(check.state, EmulatorQuiescence::Closed);
    assert_eq!(check.message, None);

    let running = fake_proc(&[("5200", "retroarch", "/usr/bin/retroarch", None)]);
    let check = ProcScanQuiescence::with_root(running.path().to_path_buf())
        .running_check("RetroArch", &|_| false);
    assert_eq!(check.state, EmulatorQuiescence::Running);
    let message = check.message.unwrap();
    assert!(
        message.contains("RetroArch is running")
            && message.contains("5200")
            && message.contains("Close it and try again"),
        "{message}"
    );

    let check = ProcScanQuiescence::with_root(running.path().to_path_buf())
        .running_check("no-such-emulator", &|_| false);
    assert_eq!(check.state, EmulatorQuiescence::Unknown);
    assert!(
        check
            .message
            .unwrap()
            .contains("does not know how to recognise")
    );

    let check = ProcScanQuiescence::with_root(running.path().join("missing"))
        .running_check("retroarch", &|_| false);
    assert_eq!(check.state, EmulatorQuiescence::Unknown);
    assert!(check.message.unwrap().contains("list of running programs"));

    use std::os::unix::fs::PermissionsExt;
    let hidden = fake_proc(&[("5300", "worker", "/usr/bin/worker", None)]);
    let cmdline = hidden.path().join("5300/cmdline");
    fs::set_permissions(&cmdline, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read(&cmdline).is_err() {
        let check = ProcScanQuiescence::with_root(hidden.path().to_path_buf())
            .running_check("retroarch", &|_| false);
        assert_eq!(check.state, EmulatorQuiescence::Unknown);
        let message = check.message.clone().unwrap();
        assert!(
            message.contains("could not see which program process 5300 is")
                && message.contains("Try again"),
            "{message}"
        );
        assert_ne!(
            crate::emulator_update::QuiescenceEvidence::from(check),
            crate::emulator_update::QuiescenceEvidence::Stopped
        );
    }
}

/// A fake process with its program file (`exe`) set: a link to `exe`, or,
/// for `None`, a file that is not a link, which reads like another user's
/// hidden program file.
fn with_program(root: &Path, pid: &str, exe: Option<&str>) {
    let link = root.join(pid).join("exe");
    match exe {
        Some(target) => std::os::unix::fs::symlink(target, link).unwrap(),
        None => fs::write(link, b"").unwrap(),
    }
}

fn check(root: &Path, emulator: &str) -> RunningCheck {
    ProcScanQuiescence::with_root(root.to_path_buf()).running_check(emulator, &|_| false)
}

/// Every way the reviewer named of running an emulator, through the
/// running check itself: a replaced program ("(deleted)"), a name the
/// kernel shortened, an AppImage, a script wrapper, a hidden program file
/// (PCSX2, which has no markers), each VICE machine, and xemu-kvm.
#[test]
fn the_running_check_recognises_every_way_an_emulator_is_run() {
    let running = |root: &Path, emulator: &str| {
        let answer = check(root, emulator);
        assert_eq!(
            answer.state,
            EmulatorQuiescence::Running,
            "{emulator}: {answer:?}"
        );
    };
    let closed = |root: &Path, emulator: &str| {
        let answer = check(root, emulator);
        assert_eq!(
            answer.state,
            EmulatorQuiescence::Closed,
            "{emulator}: {answer:?}"
        );
    };

    // Updated while running: the kernel shows "<path> (deleted)".
    let deleted = fake_proc(&[("6100", "AppRun", "./AppRun", None)]);
    with_program(
        deleted.path(),
        "6100",
        Some("/home/u/Apps/RetroArch-1.19.1-x86_64.AppImage (deleted)"),
    );
    running(deleted.path(), "retroarch");

    // A name the kernel cut to 15 characters.
    let short = fake_proc(&[("6200", "duckstation-qt-", "x", None)]);
    running(short.path(), "duckstation");

    // An AppImage: the process is AppRun, its program is inside the mount.
    let appimage = fake_proc(&[("6300", "AppRun", "/tmp/.mount_xemuQx/AppRun", None)]);
    with_program(
        appimage.path(),
        "6300",
        Some("/tmp/.mount_xemuQx/usr/bin/xemu"),
    );
    running(appimage.path(), "xemu");

    // A script that starts the emulator.
    let script = fake_proc(&[(
        "6400",
        "bash",
        "/bin/bash /home/u/bin/retroarch --verbose",
        None,
    )]);
    with_program(script.path(), "6400", Some("/usr/bin/bash"));
    running(script.path(), "retroarch");

    // A hidden program file: the emulator's name among the arguments counts
    // (PCSX2 has no markers); the same process with a readable program file
    // is the launcher it says it is.
    let hidden = fake_proc(&[(
        "6500",
        "python3",
        "/usr/bin/python3 /opt/launch.py --run pcsx2-qt",
        None,
    )]);
    with_program(hidden.path(), "6500", None);
    running(hidden.path(), "pcsx2");
    let shown = fake_proc(&[(
        "6501",
        "python3",
        "/usr/bin/python3 /opt/launch.py --run pcsx2-qt",
        None,
    )]);
    with_program(shown.path(), "6501", Some("/usr/bin/python3"));
    closed(shown.path(), "pcsx2");
    // Other users' processes all hide their program file: that alone is not
    // a reason to answer Unknown.
    let root_owned = fake_proc(&[("6502", "sshd", "/usr/sbin/sshd -D", None)]);
    with_program(root_owned.path(), "6502", None);
    closed(root_owned.path(), "pcsx2");

    // Each VICE machine is VICE.
    for program in [
        "x64", "x64sc", "xscpu64", "x64dtv", "x128", "xvic", "xplus4", "xpet", "xcbm2", "xcbm5x0",
        "vsid",
    ] {
        let vice = fake_proc(&[("6600", program, &format!("/usr/bin/{program}"), None)]);
        running(vice.path(), "vice");
    }

    // xemu-kvm, the owner's xemu, and the Flatpak.
    let kvm = fake_proc(&[("6700", "xemu-kvm", "/home/u/Applications/xemu-kvm", None)]);
    running(kvm.path(), "xemu");
    let flatpak = fake_proc(&[("6701", "bwrap", "bwrap --args 40 app.xemu.xemu", None)]);
    running(flatpak.path(), "xemu");
    // Cemu and melonDS are known too, so their panels are not always Unknown.
    let cemu = fake_proc(&[("6702", "Cemu", "/usr/bin/Cemu", None)]);
    running(cemu.path(), "cemu");
    let melonds = fake_proc(&[("6703", "melonDS", "/usr/bin/melonDS", None)]);
    running(melonds.path(), "melonds");
    let quiet = fake_proc(&[("6704", "bash", "/bin/bash", None)]);
    for emulator in [
        "xemu", "cemu", "melonds", "mame", "stella", "hatari", "azahar", "scummvm",
    ] {
        closed(quiet.path(), emulator);
    }
}

/// A renamed program (an AppImage saved under any name) is found only
/// through the chosen installation's program path, which callers pass.
#[test]
fn the_running_check_finds_a_renamed_program_through_its_path() {
    let renamed = fake_proc(&[("6800", "AppRun", "/home/u/Apps/my-ps2.AppImage", None)]);
    with_program(renamed.path(), "6800", Some("/home/u/Apps/my-ps2.AppImage"));
    assert_eq!(
        check(renamed.path(), "pcsx2").state,
        EmulatorQuiescence::Closed
    );
    let with_path = ProcScanQuiescence::with_root(renamed.path().to_path_buf())
        .with_executables([PathBuf::from("/home/u/Apps/my-ps2.AppImage")])
        .running_check("pcsx2", &|_| false);
    assert_eq!(with_path.state, EmulatorQuiescence::Running);
}

/// The PlayStation-cores exception is never the running check's answer:
/// RetroArch with only another machine's core loaded still counts.
#[test]
fn the_running_check_always_asks_about_retroarch_as_a_whole() {
    let snes = fake_proc(&[(
        "6900",
        "retroarch",
        "/usr/bin/retroarch -L /usr/lib/libretro/snes9x_libretro.so game.sfc",
        None,
    )]);
    with_program(snes.path(), "6900", Some("/usr/bin/retroarch"));
    assert_eq!(
        check(snes.path(), RETROARCH_FOR_PLAYSTATION_CARDS).state,
        EmulatorQuiescence::Running
    );
}

/// No message on screen names system internals, and every one says what to
/// do next.
#[test]
fn the_running_check_says_what_to_do() {
    let running = fake_proc(&[("7000", "pcsx2-qt", "/usr/bin/pcsx2-qt", None)]);
    let unknown_emulator = check(running.path(), "no-such-emulator");
    let no_list = check(&running.path().join("missing"), "pcsx2");
    for answer in [check(running.path(), "pcsx2"), unknown_emulator, no_list] {
        let message = answer.message.unwrap();
        assert!(!message.contains("cgroup"), "{message}");
        assert!(
            message.contains("try again")
                || message.contains("Try again")
                || message.contains("report"),
            "{message}"
        );
    }
}

/// The window thread is refused (a panic in a debug build, `Unknown` in a
/// release), and a scan that does not answer in time is `Unknown`.
#[test]
fn the_running_check_never_runs_on_the_window_thread_or_without_a_time_limit() {
    let quiet = fake_proc(&[("7100", "bash", "/bin/bash", None)]);
    let root = quiet.path().to_path_buf();
    let outcome = std::thread::spawn(move || {
        super::mark_window_thread();
        check(&root, "pcsx2")
    })
    .join();
    match outcome {
        // Only a debug build may refuse by panicking.
        Err(_) if cfg!(debug_assertions) => {}
        Err(_) => panic!("a release build must answer Unknown on the window thread, not panic"),
        Ok(answer) => assert_eq!(answer.state, EmulatorQuiescence::Unknown),
    }
}

/// A read that never returns (a command line that is really stuck, here a
/// pipe nobody writes to) ends the check as `Unknown` within its limit;
/// while that scan is stuck no second one starts, and once it ends the
/// check answers normally again.
#[test]
fn a_stuck_read_answers_unknown_in_time_and_scans_never_pile_up() {
    let stuck = fake_proc(&[("7200", "worker", "/usr/bin/worker", None)]);
    let cmdline = stuck.path().join("7200/cmdline");
    fs::remove_file(&cmdline).unwrap();
    let made = std::process::Command::new("mkfifo")
        .arg(&cmdline)
        .status()
        .unwrap();
    assert!(made.success());
    let scanner = ProcScanQuiescence::with_root(stuck.path().to_path_buf());
    let started = std::time::Instant::now();
    let answer =
        scanner.running_check_within("pcsx2", &|_| false, std::time::Duration::from_millis(500));
    assert!(started.elapsed() < std::time::Duration::from_secs(3));
    assert_eq!(answer.state, EmulatorQuiescence::Unknown);
    assert!(answer.message.unwrap().contains("took too long"));
    // Still stuck: no second scan, and the answer says why.
    let again = scanner.running_check("pcsx2", &|_| false);
    assert_eq!(again.state, EmulatorQuiescence::Unknown);
    assert!(again.message.unwrap().contains("still waiting"));
    // Unstick it (a writer closes the pipe), and the next check answers.
    // The stuck scan holds the pipe open; the path becomes an ordinary
    // file for the next scan, then the writer closes and the stuck read
    // ends.
    let writer = fs::OpenOptions::new().write(true).open(&cmdline).unwrap();
    fs::remove_file(&cmdline).unwrap();
    fs::write(&cmdline, "/usr/bin/worker").unwrap();
    drop(writer);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let answer = scanner.running_check("pcsx2", &|_| false);
        if answer.state == EmulatorQuiescence::Closed {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "{answer:?}");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// Stricter matching, in both directions for each case: the emulator is
/// still found, and the look-alike is not.
#[test]
fn look_alikes_are_not_the_emulator_and_the_emulator_still_is() {
    let state =
        |entries: &[(&str, &str, &str, Option<&Path>)], hidden: Option<&str>, emulator: &str| {
            let root = fake_proc(entries);
            if let Some(pid) = hidden {
                with_program(root.path(), pid, None);
            }
            check(root.path(), emulator).state
        };
    use EmulatorQuiescence::{Closed, Running};
    // Markers are whole words: a hidden program whose argument is a picture
    // size or a word containing the marker is not VICE or Stella.
    let x128 = [("7300", "x128", "/usr/bin/x128", None)];
    assert_eq!(state(&x128, None, "vice"), Running);
    let picture = [(
        "7301",
        "convert",
        "/usr/bin/convert -resize 1024x1280 a.png",
        None,
    )];
    assert_eq!(state(&picture, Some("7301"), "vice"), Closed);
    let hidden_vice = [("7302", "sh", "/bin/sh /opt/vice/x128", None)];
    assert_eq!(state(&hidden_vice, Some("7302"), "vice"), Running);
    let stella = [("7303", "stella", "/usr/bin/stella", None)];
    assert_eq!(state(&stella, None, "stella"), Running);
    let sky = [("7304", "python3", "/usr/bin/python3 constellation.py", None)];
    assert_eq!(state(&sky, Some("7304"), "stella"), Closed);

    // RetroArch's Flatpak given a folder named mame is not MAME; MAME's own
    // Flatpak still is.
    let retroarch = [(
        "7310",
        "flatpak",
        "/usr/bin/flatpak run --filesystem=/roms/mame org.libretro.RetroArch",
        None,
    )];
    assert_eq!(state(&retroarch, None, "mame"), Closed);
    assert_eq!(state(&retroarch, None, "retroarch"), Running);
    let mame = [(
        "7311",
        "flatpak",
        "/usr/bin/flatpak run org.mamedev.MAME",
        None,
    )];
    assert_eq!(state(&mame, None, "mame"), Running);

    // A backup script named after RetroArch is not RetroArch; a wrapper
    // named exactly like it still is.
    let backup = [(
        "7320",
        "bash",
        "/bin/bash /home/u/retroarch-backup.sh",
        None,
    )];
    assert_eq!(state(&backup, None, "retroarch"), Closed);
    let wrapper = [("7321", "bash", "/bin/bash /home/u/bin/retroarch", None)];
    assert_eq!(state(&wrapper, None, "retroarch"), Running);

    // Updating the emulator's Flatpak is not running it; running it is.
    let update = [(
        "7330",
        "flatpak",
        "/usr/bin/flatpak update net.pcsx2.PCSX2",
        None,
    )];
    assert_eq!(state(&update, None, "pcsx2"), Closed);
    let run = [(
        "7331",
        "flatpak",
        "/usr/bin/flatpak run net.pcsx2.PCSX2",
        None,
    )];
    assert_eq!(state(&run, None, "pcsx2"), Running);

    // A Flatpak scope still names its app, Hatari's id as Flathub spells it.
    let scoped = fake_proc(&[("7340", "main", "/app/bin/main", None)]);
    fs::write(
        scoped.path().join("7340/cgroup"),
        "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-flatpak-org.tuxfamily.Hatari-99.scope\n",
    )
    .unwrap();
    assert_eq!(check(scoped.path(), "hatari").state, Running);
}

/// Two checks back to back (as a caller checks again just before writing):
/// the second never finds the first one's slot still taken.
#[test]
fn two_checks_back_to_back_both_answer() {
    let quiet = fake_proc(&[("7400", "bash", "/bin/bash", None)]);
    let scanner = ProcScanQuiescence::with_root(quiet.path().to_path_buf());
    for _ in 0..50 {
        assert_eq!(
            scanner.running_check("pcsx2", &|_| false).state,
            EmulatorQuiescence::Closed
        );
        assert_eq!(
            scanner.running_check("pcsx2", &|_| false).state,
            EmulatorQuiescence::Closed
        );
    }
}

/// A marker after a `-` or `_` still names the emulator (a GNOME app scope,
/// an AppImage mount folder), and a marker inside another word still does
/// not.
#[test]
fn markers_after_a_separator_still_count() {
    use EmulatorQuiescence::{Closed, Running};
    let scoped = fake_proc(&[("7500", "main", "/opt/main", None)]);
    fs::write(
        scoped.path().join("7500/cgroup"),
        "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-gnome-retroarch-123.scope\n",
    )
    .unwrap();
    with_program(scoped.path(), "7500", None);
    assert_eq!(check(scoped.path(), "retroarch").state, Running);

    let mounted = fake_proc(&[("7501", "AppRun", "/tmp/.mount_rpcs3Ab12Cd/AppRun", None)]);
    with_program(mounted.path(), "7501", None);
    assert_eq!(check(mounted.path(), "rpcs3").state, Running);

    let picture = fake_proc(&[(
        "7502",
        "convert",
        "/usr/bin/convert 1024x1280 out_x1280.png",
        None,
    )]);
    with_program(picture.path(), "7502", None);
    assert_eq!(check(picture.path(), "vice").state, Closed);
    let sky = fake_proc(&[("7503", "python3", "/usr/bin/python3 constellation.py", None)]);
    with_program(sky.path(), "7503", None);
    assert_eq!(check(sky.path(), "stella").state, Closed);
}

/// Turns kernel leases off for this thread while it lives, and back on even
/// when the test fails, so no other test on the thread runs without them.
struct NoLeases;
impl NoLeases {
    fn new() -> Self {
        card_lease::LEASES_DISABLED.with(|disabled| disabled.set(true));
        Self
    }
}
impl Drop for NoLeases {
    fn drop(&mut self) {
        card_lease::LEASES_DISABLED.with(|disabled| disabled.set(false));
    }
}

#[test]
fn without_leases_a_complete_scan_restores_and_undoes_exactly() {
    // Network and special drives (owner 2026-12-22): no lease is granted, so
    // the write rests on the strict process scan alone. When that scan is
    // complete (root, a container) the restore and its Undo must still work,
    // with the same backup first and the same exact result.
    let _no_leases = NoLeases::new();
    let world = World::new();
    let applied = world.apply().unwrap();
    assert_eq!(
        load_ps2_restore_journal(&applied.journal_path)
            .unwrap()
            .phase,
        Ps2RestorePhase::Published
    );
    assert_eq!(fs::read(&world.backup).unwrap(), world.original);
    assert_eq!(
        sha256_hex(&world.card_bytes()),
        applied.result.post_restore_card_sha256
    );
    assert_ne!(world.card_bytes(), world.original);
    assert!(world.stray_temp_files().is_empty());
    undo_ps2_psu_restore_guarded(&applied.journal_path, &CLOSED, 2).unwrap();
    assert_eq!(world.card_bytes(), world.original);
    assert_eq!(
        load_ps2_restore_journal(&applied.journal_path)
            .unwrap()
            .phase,
        Ps2RestorePhase::Undone
    );
    assert!(world.stray_temp_files().is_empty());
}

#[test]
fn without_leases_an_incomplete_scan_refuses_and_changes_nothing() {
    // The ordinary desktop on such a drive: the scan cannot read every
    // process, so nothing is written (and the card is the same afterwards).
    let _no_leases = NoLeases::new();
    let world = World::new();
    let unknown = Fixed(EmulatorQuiescence::Unknown);
    let refused = apply_ps2_psu_restore_guarded(&world.plan(), &unknown, &world.options());
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(world.card_bytes(), world.original);
    assert!(world.stray_temp_files().is_empty());
}
