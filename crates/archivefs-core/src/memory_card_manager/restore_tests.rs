//! Whole-card restore. Every card, backup and journal is a synthetic file in
//! a temporary folder.

use super::backup::{
    CardBackup, SourceStorage, backup_card, discard_unused_repair, list_backups, repaired_backup,
};
use super::restore::{
    Places, RestorePreview, preview, recover, restore_hooked, restore_with, undo_with,
};
use super::tests::{add_ecc, ps1_card, ps1_save, ps2_card_with_misplaced_records, psu};
use super::*;
use crate::memory_card_inventory::restore_guard::{
    Ps2RecoveryOutcome, Ps2RestoreStep, SIMULATED_CRASH, load_ps2_restore_journal, undo_with_hook,
};
use crate::memory_card_inventory::tests::ps2_inventory_fixture;
use crate::save_library::storage::{Guard, Mounts};
use crate::save_snapshots::tree_restore::safety::{
    DirectorySaveBinding, EmulatorQuiescence, QuiescenceProvider,
};

/// Answers for one emulator; every other one is closed.
struct Only(&'static str, EmulatorQuiescence);
impl QuiescenceProvider for Only {
    fn observe(&self, binding: &DirectorySaveBinding) -> EmulatorQuiescence {
        if binding.emulator == self.0 {
            self.1
        } else {
            EmulatorQuiescence::Closed
        }
    }
}
const CLOSED: Only = Only("none", EmulatorQuiescence::Closed);

/// Test folders count as being on one ext4 drive with this identity, whatever
/// the machine that runs the tests has. Only on this thread, until dropped.
struct OneDrive;
impl OneDrive {
    fn new() -> Self {
        Self::is(77);
        Self
    }

    fn is(id: u64) {
        use crate::recovery::{disk_identity as disk, prepared_media as media};
        disk::EXT4_OVERRIDE.with(|hook| *hook.borrow_mut() = Some(Box::new(|_| Some(true))));
        disk::SAME_IDENTITY_OVERRIDE
            .with(|hook| *hook.borrow_mut() = Some(Box::new(|_| Some(Ok(1)))));
        media::FILESYSTEM_OVERRIDE.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |_| {
                Some(media::Filesystem {
                    device: 1,
                    id: Some(id),
                })
            }));
        });
    }

    /// No identity that could be verified.
    fn none() {
        let disk = &crate::recovery::disk_identity::EXT4_OVERRIDE;
        disk.with(|hook| *hook.borrow_mut() = Some(Box::new(|_| Some(false))));
    }
}
impl Drop for OneDrive {
    fn drop(&mut self) {
        use crate::recovery::{disk_identity as disk, prepared_media as media};
        disk::EXT4_OVERRIDE.with(|hook| *hook.borrow_mut() = None);
        disk::SAME_IDENTITY_OVERRIDE.with(|hook| *hook.borrow_mut() = None);
        media::FILESYSTEM_OVERRIDE.with(|hook| *hook.borrow_mut() = None);
    }
}

struct World {
    _drive: OneDrive,
    dir: tempfile::TempDir,
    card: PathBuf,
    places: Places,
    backup: CardBackup,
    before: Vec<u8>,
    after: Vec<u8>,
}

impl World {
    /// `before` is backed up, then the card is played on and becomes `after`.
    fn new(before: Vec<u8>, after: Vec<u8>) -> Self {
        let drive = OneDrive::new();
        let dir = tempfile::tempdir().unwrap();
        let places = Places {
            backups: dir.path().join("data/memory-card-backups"),
            journals: dir.path().join("data/card-change-journals"),
        };
        let cards = dir.path().join("cards");
        fs::create_dir(&cards).unwrap();
        let card = cards.join("card.mcd");
        fs::write(&card, &before).unwrap();
        let backup = backup_card(&card, &places.backups).unwrap();
        fs::write(&card, &after).unwrap();
        Self {
            _drive: drive,
            dir,
            card,
            places,
            backup,
            before,
            after,
        }
    }

    fn ps1() -> Self {
        Self::new(
            ps1_card(&[ps1_save("BASLUS-00594GAME", 1, "Crash 2 Save")]),
            ps1_card(&[ps1_save("BESCES-01237DATA", 2, "Tomb File")]),
        )
    }

    fn preview(&self) -> Result<RestorePreview, CardError> {
        preview(&self.backup.record_file(), None, &Guard::default())
    }

    fn restore(&self, preview: &RestorePreview) -> Result<super::restore::Restored, CardError> {
        restore_with(preview, &self.places, &Guard::default(), &CLOSED)
    }

    fn now(&self) -> Vec<u8> {
        fs::read(&self.card).unwrap()
    }

    /// Nothing at all is left in the card's folder.
    fn empty(&self) {
        assert_eq!(
            fs::read_dir(self.card.parent().unwrap()).unwrap().count(),
            0
        );
    }

    /// Nothing but the card is left in its folder.
    fn tidy(&self) {
        let names: Vec<_> = fs::read_dir(self.card.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, ["card.mcd"]);
    }
}

/// The process ends at this step.
fn crash_at(step: Ps2RestoreStep) -> impl Fn(Ps2RestoreStep) -> std::io::Result<()> {
    move |at| {
        if at == step {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                SIMULATED_CRASH,
            ));
        }
        Ok(())
    }
}

fn refused(result: Result<impl std::fmt::Debug, CardError>, words: &str) {
    let text = result.expect_err("refused").to_string();
    assert!(text.contains(words), "{text}");
}

#[test]
fn a_whole_card_comes_back_and_undo_returns_the_other_byte_for_byte() {
    let data = ps2_inventory_fixture();
    let mut played = data.clone();
    // A byte of a save's own content, past every structure.
    let last = played.len() - 1;
    played[last] ^= 0x55;
    for (before, after) in [
        (
            ps1_card(&[ps1_save("BASLUS-00594GAME", 1, "Crash 2 Save")]),
            ps1_card(&[ps1_save("BESCES-01237DATA", 2, "Tomb File")]),
        ),
        (data.clone(), played.clone()),
        // With ECC, the way PCSX2 writes its cards.
        (add_ecc(&data), add_ecc(&played)),
    ] {
        let world = World::new(before, after);
        let preview = world.preview().unwrap();
        let done = world.restore(&preview).unwrap();
        assert_eq!(world.now(), world.before);
        assert_eq!(
            fs::read(done.previous.as_ref().unwrap()).unwrap(),
            world.after
        );
        assert_eq!(done.notice, None);
        world.tidy();
        // The previous card is itself a backup that can be restored.
        assert_eq!(list_backups(&world.places.backups).len(), 2);
        assert_eq!(super::restore::changes(&world.places).records.len(), 1);

        undo_with(&done.journal, &Guard::default(), &CLOSED).unwrap();
        assert_eq!(world.now(), world.after);
        world.tidy();
        refused(
            undo_with(&done.journal, &Guard::default(), &CLOSED),
            "already undone",
        );
    }
}

#[test]
fn the_preview_names_what_comes_back_and_what_goes() {
    let world = World::ps1();
    let preview = world.preview().unwrap();
    assert_eq!(preview.saves_after, ["BASLUS-00594GAME"]);
    assert_eq!(preview.saves_lost, ["BESCES-01237DATA"]);
    assert!(!preview.card_unreadable);
    assert_eq!(world.now(), world.after);
    assert!(!world.places.journals.exists());
}

#[test]
fn every_emulator_that_may_hold_a_card_refuses_restore_and_undo() {
    let world = World::ps1();
    let preview = world.preview().unwrap();
    for emulator in [
        "pcsx2",
        "duckstation",
        "retroarch playstation",
        "rpcs3",
        "other playstation",
    ] {
        for state in [
            EmulatorQuiescence::Running,
            EmulatorQuiescence::CardInUse,
            EmulatorQuiescence::Unknown,
        ] {
            let seen = Only(emulator, state);
            let result = restore_with(&preview, &world.places, &Guard::default(), &seen);
            assert!(result.is_err(), "{emulator} {state:?}");
            assert_eq!(world.now(), world.after);
        }
    }
    refused(
        restore_with(
            &preview,
            &world.places,
            &Guard::default(),
            &Only("duckstation", EmulatorQuiescence::Running),
        ),
        "DuckStation is running",
    );
    world.tidy();
    let done = world.restore(&preview).unwrap();
    refused(
        undo_with(
            &done.journal,
            &Guard::default(),
            &Only("retroarch playstation", EmulatorQuiescence::Running),
        ),
        "RetroArch is running",
    );
    assert_eq!(world.now(), world.before);
}

#[test]
fn a_card_open_for_writing_is_refused() {
    let world = World::ps1();
    let preview = world.preview().unwrap();
    let open = fs::OpenOptions::new()
        .write(true)
        .open(&world.card)
        .unwrap();
    assert!(world.restore(&preview).is_err());
    assert_eq!(world.now(), world.after);
    drop(open);
    world.restore(&preview).unwrap();
}

#[test]
fn a_card_changed_after_the_preview_or_after_the_restore_is_kept() {
    let world = World::ps1();
    let preview = world.preview().unwrap();
    let third = ps1_card(&[ps1_save("BASLUS-00001MORE", 1, "Played on")]);
    fs::write(&world.card, &third).unwrap();
    refused(world.restore(&preview), "changed after it was shown");
    assert_eq!(world.now(), third);
    world.tidy();

    let done = world.restore(&world.preview().unwrap()).unwrap();
    let fourth = ps1_card(&[ps1_save("BASLUS-00002MORE", 1, "Played again")]);
    fs::write(&world.card, &fourth).unwrap();
    refused(
        undo_with(&done.journal, &Guard::default(), &CLOSED),
        "Undo is not possible",
    );
    assert_eq!(world.now(), fourth);
}

#[test]
fn a_damaged_or_replaced_backup_is_never_restored() {
    let world = World::ps1();
    let shown = world.preview().unwrap();
    let mut damaged = world.before.clone();
    damaged[20_000] ^= 1;
    fs::write(&world.backup.backup_file, &damaged).unwrap();
    refused(world.preview(), "no longer matches its record");
    refused(world.restore(&shown), "backup changed");
    fs::remove_file(&world.backup.backup_file).unwrap();
    std::os::unix::fs::symlink(&world.card, &world.backup.backup_file).unwrap();
    assert!(world.preview().is_err());
    assert!(world.restore(&shown).is_err());
    assert_eq!(world.now(), world.after);
    world.tidy();
}

#[test]
fn only_a_card_of_the_same_kind_and_size_is_replaced() {
    let world = World::ps1();
    let record = world.backup.record_file();
    let other = world.dir.path().join("other.ps2");
    fs::write(&other, ps2_inventory_fixture()).unwrap();
    refused(
        preview(&record, Some(&other), &Guard::default()),
        "the backup is a PS1 card",
    );
    // A file of the right size that is no card: only at the backup's own place.
    let file = vec![7u8; world.before.len()];
    fs::write(&other, &file).unwrap();
    refused(
        preview(&record, Some(&other), &Guard::default()),
        "Not a memory card EmuWiz reads",
    );
    fs::write(&world.card, &file).unwrap();
    let shown = world.preview().unwrap();
    assert!(shown.card_unreadable);
    let done = world.restore(&shown).unwrap();
    assert_eq!(world.now(), world.before);
    assert_eq!(fs::read(done.previous.as_ref().unwrap()).unwrap(), file);
    undo_with(&done.journal, &Guard::default(), &CLOSED).unwrap();
    assert_eq!(world.now(), file);
}

#[test]
fn a_linked_card_is_refused() {
    let world = World::ps1();
    let real = world.dir.path().join("real.mcd");
    fs::rename(&world.card, &real).unwrap();
    std::os::unix::fs::symlink(&real, &world.card).unwrap();
    assert!(world.preview().is_err());
    assert_eq!(fs::read(&real).unwrap(), world.after);
}

#[test]
fn other_storage_is_not_read_or_written() {
    let world = World::ps1();
    let shown = world.preview().unwrap();
    let away = Guard {
        fixed: Some(Mounts::default()),
    };
    assert!(preview(&world.backup.record_file(), None, &away).is_err());
    assert!(restore_with(&shown, &world.places, &away, &CLOSED).is_err());
    let done = world.restore(&shown).unwrap();
    assert!(undo_with(&done.journal, &away, &CLOSED).is_err());
    assert!(recover(&done.journal, &away).is_err());
    assert_eq!(world.now(), world.before);
}

#[test]
fn the_same_content_is_not_written_again() {
    let world = World::ps1();
    fs::write(&world.card, &world.before).unwrap();
    refused(
        world.restore(&world.preview().unwrap()),
        "already has exactly this content",
    );
}

#[test]
fn recovery_leaves_a_finished_restore_alone() {
    let world = World::ps1();
    let done = world.restore(&world.preview().unwrap()).unwrap();
    assert!(matches!(
        recover(&done.journal, &Guard::default()).unwrap(),
        Ps2RecoveryOutcome::NothingToDo(_)
    ));
    let journal = load_ps2_restore_journal(&done.journal).unwrap();
    assert_eq!(journal.psu_path, world.backup.backup_file);
    assert_eq!(world.now(), world.before);
}

#[test]
fn a_crash_at_any_step_leaves_one_whole_card_and_recovery_says_which() {
    for step in [
        Ps2RestoreStep::AfterIntent,
        Ps2RestoreStep::BeforeBackupCreate,
        Ps2RestoreStep::AfterBackup,
        Ps2RestoreStep::BeforeStageCreate,
        Ps2RestoreStep::AfterStaged,
        Ps2RestoreStep::BeforeRename,
        Ps2RestoreStep::AfterRename,
    ] {
        let world = World::ps1();
        let reached = std::cell::Cell::new(false);
        let crash = |at| {
            if at == step {
                reached.set(true);
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Interrupted,
                    SIMULATED_CRASH,
                ));
            }
            Ok(())
        };
        let shown = world.preview().unwrap();
        let result = restore_hooked(&shown, &world.places, &Guard::default(), &CLOSED, &crash);
        assert!(result.is_err());
        assert!(reached.get(), "{step:?}");
        let published = step == Ps2RestoreStep::AfterRename;
        let expected = if published {
            &world.before
        } else {
            &world.after
        };
        assert_eq!(&world.now(), expected, "{step:?}");
        let changes = super::restore::changes(&world.places);
        let journal = changes.records[0].path.clone();
        assert!(changes.records[0].needs_recovery, "{step:?}");
        let outcome = recover(&journal, &Guard::default()).unwrap();
        assert_eq!(&world.now(), expected, "{step:?}: recovery wrote the card");
        world.tidy();
        if published {
            assert_eq!(outcome, Ps2RecoveryOutcome::ConfirmedPublished);
            undo_with(&journal, &Guard::default(), &CLOSED).unwrap();
            assert_eq!(world.now(), world.after);
        } else {
            assert!(
                matches!(
                    outcome,
                    Ps2RecoveryOutcome::AbandonedBeforePublication
                        | Ps2RecoveryOutcome::NotPublished
                ),
                "{step:?}: {outcome:?}"
            );
        }
    }
}

/// DuckStation starts once the new card is staged.
struct Late<'a>(&'a std::cell::Cell<bool>);
impl QuiescenceProvider for Late<'_> {
    fn observe(&self, binding: &DirectorySaveBinding) -> EmulatorQuiescence {
        if self.0.get() && binding.emulator == "duckstation" {
            EmulatorQuiescence::Running
        } else {
            EmulatorQuiescence::Closed
        }
    }
}

#[test]
fn an_emulator_that_starts_mid_way_stops_it() {
    let world = World::ps1();
    let shown = world.preview().unwrap();
    let started = std::cell::Cell::new(false);
    let hook = |at| {
        started.set(at == Ps2RestoreStep::AfterStaged || started.get());
        Ok(())
    };
    refused(
        restore_hooked(
            &shown,
            &world.places,
            &Guard::default(),
            &Late(&started),
            &hook,
        ),
        "DuckStation is running",
    );
    assert_eq!(world.now(), world.after);
    world.tidy();
}

#[test]
fn an_edit_that_arrives_mid_way_is_kept() {
    let world = World::ps1();
    let shown = world.preview().unwrap();
    let third = ps1_card(&[ps1_save("BASLUS-00001MORE", 1, "Played on")]);
    let hook = |at| {
        if at == Ps2RestoreStep::AfterStaged {
            fs::write(&world.card, &third)?;
        }
        Ok(())
    };
    refused(
        restore_hooked(&shown, &world.places, &Guard::default(), &CLOSED, &hook),
        "changed after it was shown",
    );
    assert_eq!(world.now(), third);
    world.tidy();
}

/// PS1, PS2 and PS2 with ECC: the card, and the same card played on.
fn kinds() -> [(Vec<u8>, Vec<u8>); 3] {
    let data = ps2_inventory_fixture();
    let mut played = data.clone();
    let last = played.len() - 1;
    played[last] ^= 0x55;
    [
        (
            ps1_card(&[ps1_save("BASLUS-00594GAME", 1, "Crash 2 Save")]),
            ps1_card(&[ps1_save("BESCES-01237DATA", 2, "Tomb File")]),
        ),
        (data.clone(), played.clone()),
        (add_ecc(&data), add_ecc(&played)),
    ]
}

#[test]
fn a_damaged_or_cut_short_card_is_replaced_at_its_own_place_and_undo_returns_it() {
    for (before, after) in kinds() {
        let half = after[..after.len() / 2].to_vec();
        let short = after[..100].to_vec();
        let mut long = vec![7u8; after.len()];
        long.extend([7u8; 512]);
        for damaged in [half, short, Vec::new(), long] {
            let world = World::new(before.clone(), damaged.clone());
            let shown = world.preview().unwrap();
            assert!(shown.card_unreadable, "{} bytes", damaged.len());
            assert_eq!(shown.wrong_size, Some(damaged.len() as u64));
            assert!(!shown.creates());
            let done = world.restore(&shown).unwrap();
            assert_eq!(world.now(), before);
            assert_eq!(fs::read(done.previous.as_ref().unwrap()).unwrap(), damaged);
            assert_eq!(done.notice, None);
            undo_with(&done.journal, &Guard::default(), &CLOSED).unwrap();
            assert_eq!(world.now(), damaged);
            world.tidy();
            // The same file anywhere else may be somebody else's.
            let other = world.dir.path().join("other.mcd");
            fs::write(&other, &damaged).unwrap();
            assert!(preview(&world.backup.record_file(), Some(&other), &Guard::default()).is_err());
            assert_eq!(fs::read(&other).unwrap(), damaged);
        }
    }
}

#[test]
fn a_missing_card_is_put_back_and_undo_leaves_the_place_empty() {
    for (before, after) in kinds() {
        let world = World::new(before, after);
        fs::remove_file(&world.card).unwrap();
        let shown = world.preview().unwrap();
        assert!(shown.creates());
        assert!(shown.saves_lost.is_empty());
        assert!(!world.card.exists());
        let done = world.restore(&shown).unwrap();
        assert_eq!(world.now(), world.before);
        assert_eq!(done.previous, None);
        world.tidy();
        assert_eq!(list_backups(&world.places.backups).len(), 1);
        let changes = super::restore::changes(&world.places);
        assert!(changes.records[0].undo_available && !changes.records[0].needs_attention);
        assert!(matches!(
            recover(&done.journal, &Guard::default()).unwrap(),
            Ps2RecoveryOutcome::NothingToDo(_)
        ));

        undo_with(&done.journal, &Guard::default(), &CLOSED).unwrap();
        world.empty();
        assert_eq!(
            fs::read(&world.backup.backup_file).unwrap(),
            world.before,
            "the backup stays"
        );
        refused(
            undo_with(&done.journal, &Guard::default(), &CLOSED),
            "already undone",
        );
        world.empty();
        // And again, from the same backup.
        world.restore(&world.preview().unwrap()).unwrap();
        assert_eq!(world.now(), world.before);
    }
}

#[test]
fn a_backup_goes_to_a_new_place_and_the_card_it_came_from_is_untouched() {
    let world = World::ps1();
    let folder = world.dir.path().join("elsewhere");
    fs::create_dir(&folder).unwrap();
    let place = folder.join("copy.mcd");
    let record = world.backup.record_file();
    let shown = preview(&record, Some(&place), &Guard::default()).unwrap();
    assert!(shown.creates() && shown.card == place);
    let done = world.restore(&shown).unwrap();
    assert_eq!(fs::read(&place).unwrap(), world.before);
    assert_eq!(world.now(), world.after);
    undo_with(&done.journal, &Guard::default(), &CLOSED).unwrap();
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);

    // A card that is already there is kept as a backup first.
    let third = ps1_card(&[ps1_save("BASLUS-00001MORE", 1, "Another card")]);
    fs::write(&place, &third).unwrap();
    let shown = preview(&record, Some(&place), &Guard::default()).unwrap();
    assert_eq!(shown.saves_lost, ["BASLUS-00001MORE"]);
    let done = world.restore(&shown).unwrap();
    assert_eq!(fs::read(&place).unwrap(), world.before);
    assert_eq!(fs::read(done.previous.as_ref().unwrap()).unwrap(), third);
    undo_with(&done.journal, &Guard::default(), &CLOSED).unwrap();
    assert_eq!(fs::read(&place).unwrap(), third);
    assert_eq!(world.now(), world.after);
}

#[test]
fn places_that_cannot_take_a_card_are_refused() {
    let world = World::ps1();
    let record = world.backup.record_file();
    let at = |place: &Path| preview(&record, Some(place), &Guard::default());
    refused(
        at(&world.dir.path().join("gone/card.mcd")),
        "its storage may not be connected",
    );
    let dangling = world.dir.path().join("dangling.mcd");
    std::os::unix::fs::symlink(world.dir.path().join("gone/card.mcd"), &dangling).unwrap();
    assert!(at(&dangling).is_err());
    refused(
        at(&world.places.backups.join("new.mcd")),
        "among EmuWiz's own backups",
    );
    let folder = world.dir.path().join("folder");
    fs::create_dir(&folder).unwrap();
    assert!(at(&folder).is_err());
    let away = Guard {
        fixed: Some(Mounts::default()),
    };
    let place = world.dir.path().join("new.mcd");
    assert!(preview(&record, Some(&place), &away).is_err());
    let shown = at(&place).unwrap();
    assert!(restore_with(&shown, &world.places, &away, &CLOSED).is_err());
    fs::create_dir_all(&world.places.journals).unwrap();
    let among = at(&world.places.journals.join("new.mcd")).unwrap();
    refused(world.restore(&among), "among EmuWiz's own files");
    // The backup is checked for a new place too.
    let mut damaged = world.before.clone();
    damaged[20_000] ^= 1;
    fs::write(&world.backup.backup_file, &damaged).unwrap();
    refused(at(&place), "no longer matches its record");
    refused(world.restore(&shown), "backup changed");
    assert!(!place.exists());
    assert_eq!(world.now(), world.after);
}

#[test]
fn a_file_that_appears_meanwhile_is_never_overwritten() {
    let third = ps1_card(&[ps1_save("BASLUS-00001MORE", 1, "Played on")]);
    for step in [
        None,
        Some(Ps2RestoreStep::AfterIntent),
        Some(Ps2RestoreStep::AfterStaged),
        Some(Ps2RestoreStep::BeforeRename),
    ] {
        let world = World::ps1();
        fs::remove_file(&world.card).unwrap();
        let shown = world.preview().unwrap();
        if step.is_none() {
            fs::write(&world.card, &third).unwrap();
        }
        let hook = |at| {
            if Some(at) == step {
                fs::write(&world.card, &third)?;
            }
            Ok(())
        };
        refused(
            restore_hooked(&shown, &world.places, &Guard::default(), &CLOSED, &hook),
            "changed after it was shown",
        );
        assert_eq!(world.now(), third, "{step:?}");
        world.tidy();
    }
    // The other way round: a card that goes away after it was shown.
    let world = World::ps1();
    let shown = world.preview().unwrap();
    fs::remove_file(&world.card).unwrap();
    refused(world.restore(&shown), "changed after it was shown");
    world.empty();
}

#[test]
fn undo_of_a_card_that_was_missing_keeps_whatever_came_after() {
    let third = ps1_card(&[ps1_save("BASLUS-00001MORE", 1, "Played on")]);
    let restored = || {
        let world = World::ps1();
        fs::remove_file(&world.card).unwrap();
        let done = world.restore(&world.preview().unwrap()).unwrap();
        (world, done.journal)
    };
    let replace = |world: &World, content: &[u8]| {
        let aside = world.dir.path().join("aside");
        fs::write(&aside, content).unwrap();
        fs::rename(&aside, &world.card)
    };
    // Written to, and put back to the very same content by somebody else.
    let (world, journal) = restored();
    fs::write(&world.card, &third).unwrap();
    refused(
        undo_with(&journal, &Guard::default(), &CLOSED),
        "Undo is not possible",
    );
    assert_eq!(world.now(), third);
    replace(&world, &world.before).unwrap();
    refused(
        undo_with(&journal, &Guard::default(), &CLOSED),
        "Undo is not possible",
    );
    assert_eq!(world.now(), world.before);
    // Already taken away: nothing is made.
    fs::remove_file(&world.card).unwrap();
    refused(
        undo_with(&journal, &Guard::default(), &CLOSED),
        "Undo is not possible",
    );
    world.empty();

    // At the last moment.
    let (world, journal) = restored();
    let hook = |at| {
        if at == Ps2RestoreStep::BeforeUndoRename {
            replace(&world, &third)?;
        }
        Ok(())
    };
    assert!(undo_with_hook(&journal, &CLOSED, 5, &hook).is_err());
    assert_eq!(world.now(), third);
    world.tidy();

    // A new card where the old one was, after it was taken aside: both stay.
    let (world, journal) = restored();
    let hook = |at| {
        if at == Ps2RestoreStep::AfterUndoRename {
            fs::write(&world.card, &third)?;
        }
        Ok(())
    };
    undo_with_hook(&journal, &CLOSED, 5, &hook).unwrap();
    assert_eq!(world.now(), third);
    world.tidy();

    // Its backup is gone, so this is the only copy.
    let (world, journal) = restored();
    let kept = world.dir.path().join("kept");
    fs::rename(&world.backup.backup_file, &kept).unwrap();
    assert!(undo_with(&journal, &Guard::default(), &CLOSED).is_err());
    let mut damaged = world.before.clone();
    damaged[20_000] ^= 1;
    fs::write(&world.backup.backup_file, &damaged).unwrap();
    refused(
        undo_with(&journal, &Guard::default(), &CLOSED),
        "missing or changed",
    );
    assert_eq!(world.now(), world.before);
    fs::rename(&kept, &world.backup.backup_file).unwrap();

    // Open in a program.
    let open = fs::OpenOptions::new()
        .write(true)
        .open(&world.card)
        .unwrap();
    assert!(undo_with(&journal, &Guard::default(), &CLOSED).is_err());
    assert_eq!(world.now(), world.before);
    drop(open);
    undo_with(&journal, &Guard::default(), &CLOSED).unwrap();
    world.empty();
}

#[test]
fn every_emulator_refuses_a_missing_card_and_its_undo() {
    for emulator in [
        "pcsx2",
        "duckstation",
        "retroarch playstation",
        "rpcs3",
        "other playstation",
    ] {
        for state in [
            EmulatorQuiescence::Running,
            EmulatorQuiescence::CardInUse,
            EmulatorQuiescence::Unknown,
        ] {
            let world = World::ps1();
            fs::remove_file(&world.card).unwrap();
            let shown = world.preview().unwrap();
            let seen = Only(emulator, state);
            let result = restore_with(&shown, &world.places, &Guard::default(), &seen);
            assert!(result.is_err(), "{emulator} {state:?}");
            world.empty();
            let done = world.restore(&shown).unwrap();
            assert!(
                undo_with(&done.journal, &Guard::default(), &seen).is_err(),
                "{emulator} {state:?}"
            );
            assert_eq!(world.now(), world.before);
            world.tidy();
        }
    }
    let world = World::ps1();
    fs::remove_file(&world.card).unwrap();
    let started = std::cell::Cell::new(false);
    let hook = |at| {
        started.set(at == Ps2RestoreStep::AfterStaged || started.get());
        Ok(())
    };
    refused(
        restore_hooked(
            &world.preview().unwrap(),
            &world.places,
            &Guard::default(),
            &Late(&started),
            &hook,
        ),
        "DuckStation is running",
    );
    world.empty();
}

#[test]
fn a_crash_while_a_missing_card_is_put_back_is_judged_rightly() {
    for step in [
        Ps2RestoreStep::AfterIntent,
        Ps2RestoreStep::BeforeStageCreate,
        Ps2RestoreStep::AfterStaged,
        Ps2RestoreStep::BeforeRename,
        Ps2RestoreStep::AfterRename,
    ] {
        let world = World::ps1();
        fs::remove_file(&world.card).unwrap();
        let shown = world.preview().unwrap();
        let result = restore_hooked(
            &shown,
            &world.places,
            &Guard::default(),
            &CLOSED,
            &crash_at(step),
        );
        refused(result, SIMULATED_CRASH);
        let journal = super::restore::changes(&world.places).records[0]
            .path
            .clone();
        let outcome = recover(&journal, &Guard::default()).unwrap();
        if step == Ps2RestoreStep::AfterRename {
            assert_eq!(outcome, Ps2RecoveryOutcome::ConfirmedPublished);
            assert_eq!(world.now(), world.before);
            world.tidy();
            undo_with(&journal, &Guard::default(), &CLOSED).unwrap();
        } else {
            assert!(
                matches!(
                    outcome,
                    Ps2RecoveryOutcome::AbandonedBeforePublication
                        | Ps2RecoveryOutcome::NotPublished
                ),
                "{step:?}: {outcome:?}"
            );
        }
        world.empty();
    }
    // Played on after the crash: kept, and never called ours.
    let world = World::ps1();
    fs::remove_file(&world.card).unwrap();
    let crash = crash_at(Ps2RestoreStep::AfterRename);
    let shown = world.preview().unwrap();
    let result = restore_hooked(&shown, &world.places, &Guard::default(), &CLOSED, &crash);
    assert!(result.is_err());
    fs::write(&world.card, &world.after).unwrap();
    let journal = super::restore::changes(&world.places).records[0]
        .path
        .clone();
    assert!(matches!(
        recover(&journal, &Guard::default()).unwrap(),
        Ps2RecoveryOutcome::NeedsAttention(_)
    ));
    assert!(undo_with(&journal, &Guard::default(), &CLOSED).is_err());
    assert_eq!(world.now(), world.after);
}

#[test]
fn a_crash_during_undo_of_a_missing_card_is_judged_rightly() {
    for (step, appears) in [
        (Ps2RestoreStep::BeforeUndoRename, false),
        (Ps2RestoreStep::AfterUndoRename, false),
        (Ps2RestoreStep::AfterUndoRename, true),
    ] {
        let world = World::ps1();
        fs::remove_file(&world.card).unwrap();
        let journal = world.restore(&world.preview().unwrap()).unwrap().journal;
        assert!(undo_with_hook(&journal, &CLOSED, 5, &crash_at(step)).is_err());
        if appears {
            fs::write(&world.card, &world.after).unwrap();
        }
        let outcome = recover(&journal, &Guard::default()).unwrap();
        if step == Ps2RestoreStep::BeforeUndoRename {
            assert_eq!(outcome, Ps2RecoveryOutcome::UndoNotApplied);
            assert_eq!(world.now(), world.before);
            undo_with(&journal, &Guard::default(), &CLOSED).unwrap();
            world.empty();
        } else {
            assert_eq!(outcome, Ps2RecoveryOutcome::UndoCompleted);
            if appears {
                assert_eq!(world.now(), world.after);
                world.tidy();
            } else {
                world.empty();
            }
        }
    }
}

#[test]
fn a_program_that_opened_the_card_during_an_interrupted_undo_keeps_it() {
    let world = World::ps1();
    fs::remove_file(&world.card).unwrap();
    let journal = world.restore(&world.preview().unwrap()).unwrap().journal;
    let crash = crash_at(Ps2RestoreStep::AfterUndoRename);
    assert!(undo_with_hook(&journal, &CLOSED, 5, &crash).is_err());
    let aside = fs::read_dir(world.card.parent().unwrap())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let open = fs::OpenOptions::new().write(true).open(&aside).unwrap();
    assert!(matches!(
        recover(&journal, &Guard::default()).unwrap(),
        Ps2RecoveryOutcome::NeedsAttention(_)
    ));
    assert_eq!(fs::read(&aside).unwrap(), world.before);
    drop(open);
    assert_eq!(
        recover(&journal, &Guard::default()).unwrap(),
        Ps2RecoveryOutcome::UndoCompleted
    );
    world.empty();
}

/// The folder is exchanged, as when a drive is unmounted or another mounted.
fn exchange(folder: &Path, away: &Path) {
    fs::rename(folder, away).unwrap();
    fs::create_dir(folder).unwrap();
}

#[test]
fn a_drive_taken_away_after_the_question_is_never_written_below() {
    // A chosen place, the card's own place without and with a known drive.
    for (chosen, known) in [(true, true), (true, false), (false, true)] {
        for late in [false, true] {
            let world = World::ps1();
            fs::remove_file(&world.card).unwrap();
            let record = world.backup.record_file();
            let place = if known { "elsewhere" } else { "cards" };
            let folder = world.dir.path().join(if chosen { place } else { "cards" });
            let _ = fs::create_dir(&folder);
            if !known {
                let backup = CardBackup {
                    source_storage: None,
                    ..world.backup.clone()
                };
                fs::write(&record, serde_json::to_vec(&backup).unwrap()).unwrap();
            }
            let card = folder.join("card.mcd");
            let shown = preview(&record, chosen.then_some(&*card), &Guard::default()).unwrap();
            let away = world.dir.path().join("away");
            if !late {
                exchange(&folder, &away);
            }
            let hook = |at| {
                if late && at == Ps2RestoreStep::BeforeStageCreate {
                    exchange(&folder, &away);
                }
                assert_ne!(at, Ps2RestoreStep::AfterStaged, "nothing is staged there");
                Ok(())
            };
            let result = restore_hooked(&shown, &world.places, &Guard::default(), &CLOSED, &hook);
            refused(
                result,
                if late {
                    "changed after it was shown"
                } else {
                    "not the folder that was shown"
                },
            );
            for folder in [&folder, &away] {
                assert_eq!(fs::read_dir(folder).unwrap().count(), 0);
            }
        }
    }
}

/// A default ACL that names another user: every file made inside gets one.
/// False where the filesystem has none.
fn give_default_acl(folder: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let mut acl = 2u32.to_le_bytes().to_vec();
    for (tag, rights, who) in [
        (1u16, 7u16, u32::MAX),
        (2, 7, 12345),
        (4, 5, u32::MAX),
        (0x10, 7, u32::MAX),
        (0x20, 5, u32::MAX),
    ] {
        acl.extend(tag.to_le_bytes());
        acl.extend(rights.to_le_bytes());
        acl.extend(who.to_le_bytes());
    }
    let path = std::ffi::CString::new(folder.as_os_str().as_bytes()).unwrap();
    // SAFETY: NUL-terminated strings and a buffer of the stated length.
    unsafe {
        libc::setxattr(
            path.as_ptr(),
            c"system.posix_acl_default".as_ptr(),
            acl.as_ptr().cast(),
            acl.len(),
            0,
        ) == 0
    }
}

#[test]
fn a_card_that_undo_would_refuse_is_not_put_there_and_nothing_is_left() {
    let world = World::ps1();
    fs::remove_file(&world.card).unwrap();
    if !give_default_acl(world.card.parent().unwrap()) {
        return;
    }
    refused(
        world.restore(&world.preview().unwrap()),
        "extended attributes",
    );
    world.empty();
    let changes = super::restore::changes(&world.places);
    assert!(
        changes.records.iter().all(|change| !change.undo_available),
        "{changes:?}"
    );
    assert_eq!(
        load_ps2_restore_journal(&changes.records[0].path)
            .unwrap()
            .phase,
        crate::memory_card_inventory::restore_guard::Ps2RestorePhase::Abandoned
    );
}

#[test]
fn an_interrupted_change_is_not_judged_while_its_drive_is_away() {
    for undoing in [false, true] {
        let world = World::ps1();
        fs::remove_file(&world.card).unwrap();
        let shown = world.preview().unwrap();
        if undoing {
            let journal = world.restore(&shown).unwrap().journal;
            let crash = crash_at(Ps2RestoreStep::BeforeUndoRename);
            assert!(undo_with_hook(&journal, &CLOSED, 5, &crash).is_err());
        } else {
            let crash = crash_at(Ps2RestoreStep::AfterRename);
            let guard = Guard::default();
            assert!(restore_hooked(&shown, &world.places, &guard, &CLOSED, &crash).is_err());
        }
        let journal = super::restore::changes(&world.places).records[0]
            .path
            .clone();
        let recorded = fs::read(&journal).unwrap();
        let cards = world.card.parent().unwrap().to_path_buf();
        let away = world.dir.path().join("away");
        // Below the drive that is gone there is a folder of that name.
        exchange(&cards, &away);
        for other in [|| OneDrive::is(78), OneDrive::none] {
            other();
            refused(recover(&journal, &Guard::default()), "cannot be judged");
            assert_eq!(fs::read(&journal).unwrap(), recorded);
        }
        OneDrive::is(77);
        fs::remove_dir(&cards).unwrap();
        fs::rename(&away, &cards).unwrap();
        assert!(matches!(
            recover(&journal, &Guard::default()).unwrap(),
            Ps2RecoveryOutcome::ConfirmedPublished | Ps2RecoveryOutcome::UndoNotApplied
        ));
        undo_with(&journal, &Guard::default(), &CLOSED).unwrap();
        world.empty();
    }
    // A drive that cannot be told from another: only its content will do.
    let world = World::ps1();
    fs::remove_file(&world.card).unwrap();
    OneDrive::none();
    let place = world.dir.path().join("new.mcd");
    let record = world.backup.record_file();
    let shown = preview(&record, Some(&place), &Guard::default()).unwrap();
    let crash = crash_at(Ps2RestoreStep::AfterRename);
    let guard = Guard::default();
    assert!(restore_hooked(&shown, &world.places, &guard, &CLOSED, &crash).is_err());
    let journal = super::restore::changes(&world.places).records[0]
        .path
        .clone();
    let hidden = world.dir.path().join("hidden");
    fs::rename(&place, &hidden).unwrap();
    refused(recover(&journal, &guard), "cannot be judged");
    fs::rename(&hidden, &place).unwrap();
    assert_eq!(
        recover(&journal, &guard).unwrap(),
        Ps2RecoveryOutcome::ConfirmedPublished
    );
}

#[test]
fn an_interrupted_undo_keeps_the_only_copy() {
    let world = World::ps1();
    fs::remove_file(&world.card).unwrap();
    let journal = world.restore(&world.preview().unwrap()).unwrap().journal;
    let crash = crash_at(Ps2RestoreStep::AfterUndoRename);
    assert!(undo_with_hook(&journal, &CLOSED, 5, &crash).is_err());
    let aside = fs::read_dir(world.card.parent().unwrap())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let backup = &world.backup.backup_file;
    let good = world.dir.path().join("good");
    fs::rename(backup, &good).unwrap();
    for damaged in [false, true] {
        if damaged {
            fs::write(backup, &world.after).unwrap();
        }
        assert!(matches!(
            recover(&journal, &Guard::default()).unwrap(),
            Ps2RecoveryOutcome::NeedsAttention(_)
        ));
        assert_eq!(fs::read(&aside).unwrap(), world.before);
    }
    fs::remove_file(backup).unwrap();
    fs::rename(&good, backup).unwrap();
    assert_eq!(
        recover(&journal, &Guard::default()).unwrap(),
        Ps2RecoveryOutcome::UndoCompleted
    );
    world.empty();
}

/// The card's folder is gone too (and the one above it).
#[test]
fn a_missing_folder_is_made_again_only_when_confirmed_and_on_the_same_drive() {
    let _drive = OneDrive::new();
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let places = Places {
        backups: root.join("data/memory-card-backups"),
        journals: root.join("data/card-change-journals"),
    };
    let cards = root.join("emulator/memcards");
    let card = cards.join("card.mcd");
    fs::create_dir_all(&cards).unwrap();
    let before = ps1_card(&[ps1_save("BASLUS-00594GAME", 1, "Crash 2 Save")]);
    fs::write(&card, &before).unwrap();
    let backup = backup_card(&card, &places.backups).unwrap();
    let record = backup.record_file();
    let look = || preview(&record, None, &Guard::default());
    let put = |shown: &RestorePreview, emulator: &Only| {
        restore_with(shown, &places, &Guard::default(), emulator)
    };
    let gone = || assert!(!root.join("emulator").exists());
    let write = |backup: &CardBackup| {
        fs::write(&record, serde_json::to_vec(backup).unwrap()).unwrap();
    };
    fs::rename(root.join("emulator"), root.join("removed")).unwrap();

    // Another drive, or none, is at that place; or it is not known.
    let there = backup.source_storage.clone().expect("recorded");
    for storage in [
        Some(SourceStorage {
            mount_point: root.join("emulator"),
            filesystem_id: None,
        }),
        Some(SourceStorage {
            filesystem_id: Some(12345),
            ..there.clone()
        }),
    ] {
        write(&CardBackup {
            source_storage: storage,
            ..backup.clone()
        });
        refused(look(), "is not connected");
    }
    write(&CardBackup {
        source_storage: None,
        ..backup.clone()
    });
    refused(look(), "cannot tell whether the drive");
    // A place chosen by the person still works.
    let other = root.join("other.mcd");
    assert!(
        preview(&record, Some(&other), &Guard::default())
            .unwrap()
            .creates()
    );
    // The folder is there, but the drive is not: an empty mount point.
    fs::create_dir_all(&cards).unwrap();
    write(&CardBackup {
        source_storage: Some(SourceStorage {
            mount_point: cards.clone(),
            filesystem_id: None,
        }),
        ..backup.clone()
    });
    refused(look(), "is not connected");
    fs::remove_dir(&cards).unwrap();
    fs::remove_dir(root.join("emulator")).unwrap();
    write(&backup);

    // Shown, then only on a yes; nothing is left behind by a refusal.
    let mut shown = look().unwrap();
    assert_eq!(shown.card, card);
    assert_eq!(
        shown.folders_to_make,
        [root.join("emulator"), cards.clone()]
    );
    gone();
    refused(put(&shown, &CLOSED), "was not confirmed");
    shown.confirm_folders();
    for state in [EmulatorQuiescence::Running, EmulatorQuiescence::Unknown] {
        assert!(put(&shown, &Only("duckstation", state)).is_err());
        gone();
    }
    // Something is made there meanwhile.
    fs::create_dir(root.join("emulator")).unwrap();
    refused(put(&shown, &CLOSED), "changed after it was shown");
    assert_eq!(fs::read_dir(root.join("emulator")).unwrap().count(), 0);
    fs::remove_dir(root.join("emulator")).unwrap();
    // The drive is taken away after it was shown.
    let mut away = shown.clone();
    away.backup.source_storage = Some(SourceStorage {
        mount_point: root.join("emulator"),
        filesystem_id: None,
    });
    refused(put(&away, &CLOSED), "is not connected");
    gone();

    let done = put(&shown, &CLOSED).unwrap();
    assert_eq!(fs::read(&card).unwrap(), before);
    // Undo takes the card only: not the folders, nor what came since.
    let unrelated = cards.join("another.mcd");
    fs::write(&unrelated, b"somebody else's").unwrap();
    undo_with(&done.journal, &Guard::default(), &CLOSED).unwrap();
    assert!(!card.exists());
    assert_eq!(fs::read(&unrelated).unwrap(), b"somebody else's");
    assert_eq!(fs::read_dir(&cards).unwrap().count(), 1);
    assert_eq!(fs::read(&backup.backup_file).unwrap(), before);
}

#[test]
fn a_drive_that_cannot_be_told_needs_a_chosen_place() {
    let world = World::ps1();
    let record = world.backup.record_file();
    let chosen = || preview(&record, Some(&world.card), &Guard::default());
    let known = world.backup.source_storage.clone().expect("recorded");
    assert_eq!(known.filesystem_id, Some(77));
    let unknown = SourceStorage {
        filesystem_id: None,
        ..known
    };
    // A card that is there, then one that is missing.
    for missing in [false, true] {
        if missing {
            fs::remove_file(&world.card).unwrap();
        }
        for storage in [None, Some(unknown.clone())] {
            let backup = CardBackup {
                source_storage: storage,
                ..world.backup.clone()
            };
            fs::write(&record, serde_json::to_vec(&backup).unwrap()).unwrap();
            refused(world.preview(), "cannot tell whether the drive");
            let done = world.restore(&chosen().unwrap()).unwrap();
            assert_eq!(world.now(), world.before);
            undo_with(&done.journal, &Guard::default(), &CLOSED).unwrap();
        }
        let backup = serde_json::to_vec(&world.backup).unwrap();
        fs::write(&record, backup).unwrap();
        let shown = world.preview().unwrap();
        // Another drive, or one that says nothing, is there now: not even when
        // chosen, as the drive this card was on is known.
        for other in [|| OneDrive::is(78), OneDrive::none] {
            other();
            refused(world.preview(), "is not connected");
            refused(chosen(), "is not connected");
            refused(world.restore(&shown), "is not connected");
            OneDrive::is(77);
        }
    }
    world.empty();
    OneDrive::none();
    fs::write(&world.card, &world.before).unwrap();
    let storage = backup_card(&world.card, &world.dir.path().join("more")).unwrap();
    assert_eq!(storage.source_storage.unwrap().filesystem_id, None);
}

type Contents = Vec<(String, Vec<(String, Vec<u8>)>)>;

/// Every save on a card: name and its files' names and bytes, as the second
/// reader sees them.
fn ps2_contents(bytes: &[u8]) -> Contents {
    let mut saves: Vec<_> = ps2_memcard::MemoryCard::parse(bytes)
        .and_then(|card| card.saves())
        .unwrap()
        .iter()
        .map(|save| {
            let mut files: Vec<_> = save
                .files
                .iter()
                .map(|file| (file.name.clone(), file.data.clone()))
                .collect();
            files.sort();
            (save.name.clone(), files)
        })
        .collect();
    saves.sort();
    saves
}

fn repairable(card: &Path) -> Vec<String> {
    read_card(card)
        .unwrap()
        .saves
        .into_iter()
        .filter(|save| save.repairable)
        .map(|save| save.name)
        .collect()
}

/// A save an older EmuWiz wrote (games cannot find it) is offered for
/// repair, repaired through the ordinary restore with a verified backup, and
/// Undo puts the card back exactly; the saves keep exactly their files.
#[test]
fn a_ps2_save_games_cannot_find_is_repaired_with_a_verified_backup_and_undo() {
    const SAVE: &str = "BESLES-50009GAME";
    let faulty = ps2_card_with_misplaced_records(SAVE);
    for (label, bytes) in [("plain", faulty.clone()), ("ecc", add_ecc(&faulty))] {
        let world = World::new(bytes.clone(), bytes.clone());
        assert_eq!(repairable(&world.card), vec![SAVE.to_string()], "{label}");

        let repaired = repaired_backup(&world.card, SAVE, &world.places.backups).unwrap();
        let repair = repaired.repair.clone().unwrap();
        assert_eq!(repair.save_name, SAVE);
        assert_eq!(repair.card_sha256, sha256_hex(&bytes));
        assert_eq!(fs::read(&world.card).unwrap(), bytes, "{label}: only read");

        let shown = preview(&repaired.record_file(), None, &Guard::default()).unwrap();
        assert!(shown.saves_lost.is_empty(), "{label}");
        let done = world.restore(&shown).unwrap();
        let now = fs::read(&world.card).unwrap();
        assert!(repairable(&world.card).is_empty(), "{label}: repaired");
        assert_eq!(
            ps2_contents(&now),
            ps2_contents(&bytes),
            "{label}: same files"
        );
        assert!(
            read_card(&world.card).unwrap().health == CardHealth::Healthy,
            "{label}"
        );
        // Records only: a handful of pages, never the files' data.
        let page = if label == "ecc" { 528 } else { 512 };
        let changed = now
            .chunks(page)
            .zip(bytes.chunks(page))
            .filter(|(new, old)| new != old)
            .count();
        assert!(
            changed >= 1 && changed <= repair.changed_pages + 1,
            "{label}: {changed}"
        );

        undo_with(&done.journal, &Guard::default(), &CLOSED).unwrap();
        assert_eq!(
            fs::read(&world.card).unwrap(),
            bytes,
            "{label}: Undo restores"
        );
    }
}

/// A repaired copy never goes over a card that changed after it was made:
/// the progress saved meanwhile would be lost.
#[test]
fn a_repaired_copy_is_refused_once_the_card_has_changed() {
    const SAVE: &str = "BESLES-50009GAME";
    let faulty = ps2_card_with_misplaced_records(SAVE);
    let world = World::new(faulty.clone(), faulty.clone());
    let repaired = repaired_backup(&world.card, SAVE, &world.places.backups).unwrap();
    // The game saves meanwhile: a second save lands on the card.
    let dir = tempfile::tempdir().unwrap();
    let save_file = dir.path().join("other.psu");
    fs::write(&save_file, psu("BASLUS-00001NEW", "New", &[3u8; 900])).unwrap();
    let played = dir.path().join("played.ps2");
    import_save_into_copy(&world.card, &save_file, &played).unwrap();
    let played = fs::read(&played).unwrap();
    fs::write(&world.card, &played).unwrap();

    let refused = preview(&repaired.record_file(), None, &Guard::default()).unwrap_err();
    assert!(
        refused.to_string().contains("changed since this repair"),
        "{refused}"
    );
    // Nor anywhere else.
    let elsewhere = world.dir.path().join("cards/other.ps2");
    fs::write(&elsewhere, &faulty).unwrap();
    assert!(preview(&repaired.record_file(), Some(&elsewhere), &Guard::default()).is_err());
    assert_eq!(fs::read(&world.card).unwrap(), played);
}

/// A save written as the console writes it is neither flagged nor changed.
#[test]
fn a_ps2_save_with_console_records_is_not_offered_for_repair() {
    let world = World::new(
        crate::memory_card_inventory::tests::ps2_inventory_fixture(),
        crate::memory_card_inventory::tests::ps2_inventory_fixture(),
    );
    let dir = tempfile::tempdir().unwrap();
    let save_file = dir.path().join("save.psu");
    fs::write(
        &save_file,
        psu("BESLES-50009GAME", "Imported", &[1u8; 3000]),
    )
    .unwrap();
    let added = dir.path().join("added.ps2");
    import_save_into_copy(&world.card, &save_file, &added).unwrap();
    fs::copy(&added, &world.card).unwrap();
    assert!(repairable(&world.card).is_empty());
    let before = fs::read(&world.card).unwrap();
    let refused = repaired_backup(&world.card, "BESLES-50009GAME", &world.places.backups);
    assert!(refused.is_err());
    assert_eq!(fs::read(&world.card).unwrap(), before);
}

/// A repair that is refused (an emulator is running) leaves no repaired copy
/// among the backups, however often it is tried; the ordinary backup stays, and
/// a repair that was applied keeps its copy, which its journal names.
#[test]
fn refused_repairs_leave_no_stray_backups_and_an_applied_one_keeps_its_copy() {
    const SAVE: &str = "BESLES-50009GAME";
    let faulty = ps2_card_with_misplaced_records(SAVE);
    let world = World::new(faulty.clone(), faulty.clone());
    let names = |world: &World| -> Vec<String> {
        let mut found: Vec<String> = fs::read_dir(&world.places.backups)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        found.sort();
        found
    };
    let genuine = names(&world);
    assert_eq!(genuine.len(), 2, "the backup and its record: {genuine:?}");

    for _ in 0..3 {
        let repaired = repaired_backup(&world.card, SAVE, &world.places.backups).unwrap();
        let shown = preview(&repaired.record_file(), None, &Guard::default()).unwrap();
        refused(
            restore_with(
                &shown,
                &world.places,
                &Guard::default(),
                &Only("duckstation", EmulatorQuiescence::Running),
            ),
            "DuckStation is running",
        );
        let removed =
            discard_unused_repair(&repaired, &world.places.backups, &world.places.journals);
        assert!(removed.unwrap());
        assert_eq!(names(&world), genuine, "no stray copy");
    }
    assert_eq!(
        fs::read(&world.card).unwrap(),
        faulty,
        "the card never changed"
    );
    assert_eq!(list_backups(&world.places.backups).len(), 1);

    // An ordinary backup is never removed by it.
    let ordinary = list_backups(&world.places.backups).remove(0);
    assert!(
        !discard_unused_repair(&ordinary, &world.places.backups, &world.places.journals).unwrap()
    );
    assert_eq!(names(&world), genuine);

    // A repair that was applied is evidence: its journal names the copy.
    let repaired = repaired_backup(&world.card, SAVE, &world.places.backups).unwrap();
    let shown = preview(&repaired.record_file(), None, &Guard::default()).unwrap();
    world.restore(&shown).unwrap();
    assert!(
        !discard_unused_repair(&repaired, &world.places.backups, &world.places.journals).unwrap()
    );
    assert!(repaired.backup_file.exists() && repaired.record_file().exists());
}

/// A journal names the repaired copy even when the path has a quote, a
/// backslash or a newline in it (JSON escapes them, so a byte search for the
/// raw path misses it), and a journal that cannot be read as JSON leaves the
/// copy where it is: neither can be shown not to name it.
#[test]
fn a_journal_naming_an_oddly_named_repair_or_unreadable_keeps_the_copy() {
    const SAVE: &str = "BESLES-50009GAME";
    let faulty = ps2_card_with_misplaced_records(SAVE);
    let world = World::new(faulty.clone(), faulty);
    let repaired = repaired_backup(&world.card, SAVE, &world.places.backups).unwrap();
    fs::create_dir_all(&world.places.journals).unwrap();

    let odd = world
        .places
        .backups
        .join("odd-repaired-\"quote\\back\nline.mcd");
    fs::copy(&repaired.backup_file, &odd).unwrap();
    let odd_backup = CardBackup {
        backup_file: odd.clone(),
        ..repaired.clone()
    };
    let journal = world.places.journals.join("names-the-odd-copy.json");
    fs::write(
        &journal,
        serde_json::to_vec(&serde_json::json!({ "steps": [{ "from": odd }] })).unwrap(),
    )
    .unwrap();
    assert!(
        !discard_unused_repair(&odd_backup, &world.places.backups, &world.places.journals).unwrap()
    );
    assert!(odd.exists());
    fs::remove_file(&journal).unwrap();

    fs::write(world.places.journals.join("broken.json"), b"{ not json").unwrap();
    assert!(
        !discard_unused_repair(&repaired, &world.places.backups, &world.places.journals).unwrap()
    );
    assert!(repaired.backup_file.exists() && repaired.record_file().exists());
}

fn vmu_world() -> World {
    let before = vmu::tests::test_card();
    let mut after = before.clone();
    // A byte of a save's own content: the game has been played on.
    after[10] ^= 0x55;
    World::new(before, after)
}

#[test]
fn a_dreamcast_vmu_comes_back_and_undo_returns_the_other_byte_for_byte() {
    let world = vmu_world();
    let preview = world.preview().unwrap();
    assert_eq!(preview.format, CardFormat::DreamcastVmu);
    assert!(!preview.card_unreadable);
    let done = world.restore(&preview).unwrap();
    assert_eq!(world.now(), world.before);
    assert_eq!(
        fs::read(done.previous.as_ref().unwrap()).unwrap(),
        world.after
    );
    world.tidy();
    undo_with(&done.journal, &Guard::default(), &CLOSED).unwrap();
    assert_eq!(world.now(), world.after);
    world.tidy();
    refused(
        undo_with(&done.journal, &Guard::default(), &CLOSED),
        "already undone",
    );
}

#[test]
fn the_dreamcast_emulators_refuse_a_vmu_restore_and_undo() {
    let world = vmu_world();
    let preview = world.preview().unwrap();
    for emulator in ["flycast", "retroarch"] {
        for state in [
            EmulatorQuiescence::Running,
            EmulatorQuiescence::CardInUse,
            EmulatorQuiescence::Unknown,
        ] {
            let seen = Only(emulator, state);
            assert!(
                restore_with(&preview, &world.places, &Guard::default(), &seen).is_err(),
                "{emulator} {state:?}"
            );
            assert_eq!(world.now(), world.after);
        }
    }
    refused(
        restore_with(
            &preview,
            &world.places,
            &Guard::default(),
            &Only("flycast", EmulatorQuiescence::Running),
        ),
        "Flycast is running",
    );
    world.tidy();
    let done = world.restore(&preview).unwrap();
    refused(
        undo_with(
            &done.journal,
            &Guard::default(),
            &Only("flycast", EmulatorQuiescence::Running),
        ),
        "Flycast is running",
    );
    assert_eq!(world.now(), world.before);
}

#[test]
fn a_vmu_backup_is_not_put_over_a_card_of_another_kind() {
    let world = vmu_world();
    fs::write(
        &world.card,
        ps1_card(&[ps1_save("BASLUS-00594GAME", 1, "Save")]),
    )
    .unwrap();
    refused(world.preview(), "the file there is");
}

#[test]
fn a_crash_at_any_step_of_a_vmu_restore_leaves_one_whole_card_and_recovery_says_which() {
    for step in [
        Ps2RestoreStep::AfterBackup,
        Ps2RestoreStep::AfterStaged,
        Ps2RestoreStep::BeforeRename,
        Ps2RestoreStep::AfterRename,
    ] {
        let world = vmu_world();
        let shown = world.preview().unwrap();
        let result = restore_hooked(
            &shown,
            &world.places,
            &Guard::default(),
            &CLOSED,
            &crash_at(step),
        );
        assert!(result.is_err());
        let published = step == Ps2RestoreStep::AfterRename;
        let expected = if published {
            &world.before
        } else {
            &world.after
        };
        assert_eq!(&world.now(), expected, "{step:?}");
        let journal = super::restore::changes(&world.places).records[0]
            .path
            .clone();
        let outcome = recover(&journal, &Guard::default()).unwrap();
        // Recovery only judges: it never writes the card, and it does not
        // call a healthy restored VMU damaged.
        assert_eq!(&world.now(), expected, "{step:?}");
        if published {
            assert_eq!(outcome, Ps2RecoveryOutcome::ConfirmedPublished, "{step:?}");
            undo_with(&journal, &Guard::default(), &CLOSED).unwrap();
            assert_eq!(world.now(), world.after);
        }
    }
}

#[test]
fn a_cut_short_or_damaged_vmu_is_never_backed_up_as_restorable_and_never_restored() {
    let dir = tempfile::tempdir().unwrap();
    let backups = dir.path().join("backups");
    // Cut short: not a card, so not even backed up.
    let short = dir.path().join("short.bin");
    fs::write(&short, &vmu::tests::test_card()[..100_000]).unwrap();
    assert!(backup_card(&short, &backups).is_err());
    // The right size, but the table of contents points outside the card.
    let mut damaged = vmu::tests::test_card();
    damaged[255 * 512 + 0x46] = 0xFF;
    damaged[255 * 512 + 0x47] = 0xFF;
    let card = dir.path().join("damaged.bin");
    fs::write(&card, &damaged).unwrap();
    if let Ok(backup) = backup_card(&card, &backups) {
        // If a backup is kept at all, it is not put over a card.
        fs::write(&card, vmu::tests::test_card()).unwrap();
        assert!(preview(&backup.record_file(), None, &Guard::default()).is_err());
        assert_eq!(fs::read(&card).unwrap(), vmu::tests::test_card());
    }
}

#[test]
fn undo_of_a_vmu_restore_asks_the_dreamcast_emulators_even_if_the_card_cannot_be_read() {
    let world = vmu_world();
    let done = world.restore(&world.preview().unwrap()).unwrap();
    // The card becomes unreadable afterwards: the question is still asked
    // the Dreamcast way (RetroArch counts), so it is refused for that reason.
    fs::write(&world.card, b"not a card any more").unwrap();
    refused(
        undo_with(
            &done.journal,
            &Guard::default(),
            &Only("retroarch", EmulatorQuiescence::Running),
        ),
        "RetroArch is running",
    );
    assert_eq!(world.now(), b"not a card any more");
}
