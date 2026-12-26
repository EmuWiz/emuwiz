use super::*;
use crate::launch::game_working_copy::redirect_loose_into;
use std::ffi::OsString;
use std::fs;
use std::time::Duration;

/// The process scan says no emulator runs; the file leases are real.
struct NoEmulator;
impl QuiescenceProvider for NoEmulator {
    fn observe(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
        EmulatorQuiescence::Unknown
    }
    fn observe_under_card_lease(
        &self,
        _: &DirectorySaveBinding,
        _: &CardWriteLease,
    ) -> EmulatorQuiescence {
        EmulatorQuiescence::Closed
    }
}

struct EmulatorRuns;
impl QuiescenceProvider for EmulatorRuns {
    fn observe(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
        EmulatorQuiescence::Running
    }
}

struct World {
    _dir: tempfile::TempDir,
    folders: Folders,
    game: PathBuf,
    copy: PathBuf,
}

fn play(folders: &Folders, game: &Path) -> Result<PathBuf, String> {
    let mut arguments = vec![OsString::from(game)];
    redirect_loose_into(&folders.copies, game, &mut arguments, &|_| Ok(Vec::new()))?;
    Ok(PathBuf::from(&arguments[0]))
}

impl World {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let folders = Folders {
            copies: data.join("game-working"),
            snapshots: data.join("snapshots"),
            journals: data.join("kept-copy-restores"),
            status: data.join("kept-copy-backups"),
            destination: None,
            automatic: true,
            keep: 3,
        };
        fs::create_dir_all(&data).unwrap();
        let game = dir.path().join("Game.crt");
        fs::write(&game, b"pristine").unwrap();
        let copy = play(&folders, &game).unwrap();
        fs::write(&copy, b"good progress").unwrap();
        Self {
            _dir: dir,
            folders,
            game,
            copy,
        }
    }
    fn kept(&self) -> KeptCopy {
        let mut found = for_game(&self.folders, &self.game, &[], &NoEmulator);
        assert_eq!(found.len(), 1);
        found.remove(0)
    }
    fn folder(&self) -> &Path {
        self.copy.parent().unwrap()
    }
    fn restore(&self) -> TreeRestoreJournal {
        self.restore_of(&self.kept().backups[0].snapshot)
    }
    fn restore_of(&self, backup: &SaveSnapshot) -> TreeRestoreJournal {
        let preview = preview(&self.folders, backup, &NoEmulator).unwrap();
        assert!(preview.ready(), "{:?}", preview.refusals);
        restore(&self.folders, backup, &preview, &NoEmulator).unwrap()
    }
}

#[test]
fn progress_survives_a_backup_and_restore_and_undo_brings_back_the_rest() {
    let w = World::new();
    let size = w.kept().bytes.unwrap();
    let backup = back_up(&w.folders, w.folder(), &NoEmulator)
        .unwrap()
        .snapshot;
    assert_eq!(backup.manifest.source_size_bytes, size);
    assert_eq!(w.kept().backup_bytes(), size);
    fs::write(&w.copy, b"later progress").unwrap();
    let journal = w.restore();
    assert_eq!(fs::read(&w.copy).unwrap(), b"good progress");
    // It is the copy the next Play uses.
    assert_eq!(play(&w.folders, &w.game).unwrap(), w.copy);
    assert_eq!(fs::read(&w.copy).unwrap(), b"good progress");
    assert_eq!(fs::read(&w.game).unwrap(), b"pristine");
    let kept = w.kept().journal.unwrap();
    assert_eq!(kept.transaction_id, journal.transaction_id);
    undo(&kept, &NoEmulator).unwrap();
    assert_eq!(fs::read(&w.copy).unwrap(), b"later progress");
    assert!(w.kept().journal.is_none());
    assert_eq!(fs::read(&w.game).unwrap(), b"pristine");
}

#[test]
fn a_copy_that_is_gone_is_found_by_its_backup_and_restored() {
    let w = World::new();
    back_up(&w.folders, w.folder(), &NoEmulator).unwrap();
    fs::rename(w.folder(), w.folder().with_file_name("lost")).unwrap();
    assert_eq!(w.kept().bytes, None);
    w.restore();
    assert_eq!(play(&w.folders, &w.game).unwrap(), w.copy);
    assert_eq!(fs::read(&w.copy).unwrap(), b"good progress");
}

#[test]
fn a_game_in_use_is_neither_backed_up_nor_restored() {
    let w = World::new();
    assert!(back_up(&w.folders, w.folder(), &EmulatorRuns).is_err());
    assert!(w.kept().last.problem.is_some());
    assert!(w.kept().backups.is_empty());
    let backup = back_up(&w.folders, w.folder(), &NoEmulator)
        .unwrap()
        .snapshot;
    fs::write(&w.copy, b"later progress").unwrap();
    let preview_before = preview(&w.folders, &backup, &NoEmulator).unwrap();
    let open = fs::OpenOptions::new().write(true).open(&w.copy).unwrap();
    assert!(back_up(&w.folders, w.folder(), &NoEmulator).is_err());
    assert!(!preview(&w.folders, &backup, &NoEmulator).unwrap().ready());
    assert!(restore(&w.folders, &backup, &preview_before, &NoEmulator).is_err());
    assert_eq!(fs::read(&w.copy).unwrap(), b"later progress");
    drop(open);
    // Played between the preview and the confirmation: nothing is overwritten.
    fs::write(&w.copy, b"newest progress").unwrap();
    assert!(restore(&w.folders, &backup, &preview_before, &NoEmulator).is_err());
    assert_eq!(fs::read(&w.copy).unwrap(), b"newest progress");
}

#[test]
fn a_restore_is_undone_only_while_the_copy_is_as_it_left_it() {
    let w = World::new();
    back_up(&w.folders, w.folder(), &NoEmulator).unwrap();
    fs::write(&w.copy, b"later progress").unwrap();
    let journal = w.restore();
    fs::write(&w.copy, b"played since").unwrap();
    assert!(undo(&journal, &NoEmulator).is_err());
    assert_eq!(fs::read(&w.copy).unwrap(), b"played since");
}

#[test]
fn an_unsettled_restore_is_not_played() {
    let w = World::new();
    let lock = super::super::tree_restore::lock_path_for(w.folder());
    fs::write(&lock, b"someone").unwrap();
    assert!(play(&w.folders, &w.game).unwrap_err().contains("restore"));
    fs::remove_file(&lock).unwrap();
    play(&w.folders, &w.game).unwrap();
}

#[test]
fn only_the_games_own_copies_are_offered() {
    let w = World::new();
    back_up(&w.folders, w.folder(), &NoEmulator).unwrap();
    let other = w.game.with_file_name("Other.crt");
    fs::write(&other, b"another game").unwrap();
    assert!(for_game(&w.folders, &other, &[], &NoEmulator).is_empty());
    // Renamed by EmuWiz: found by the name it was played under.
    let found = for_game(
        &w.folders,
        &other,
        std::slice::from_ref(&w.game),
        &NoEmulator,
    );
    assert_eq!(found.len(), 1);
    // Anything that is not a kept folder is refused.
    let outside = w.game.parent().unwrap();
    assert!(back_up(&w.folders, outside, &NoEmulator).is_err());
    assert!(back_up(&w.folders, &w.folders.copies, &NoEmulator).is_err());
}

#[test]
fn a_damaged_backup_is_never_restored() {
    let w = World::new();
    let backup = back_up(&w.folders, w.folder(), &NoEmulator)
        .unwrap()
        .snapshot;
    fs::write(&w.copy, b"later progress").unwrap();
    fs::write(backup.storage_path.join("files/Game.crt"), b"bad progress!").unwrap();
    let refused = match preview(&w.folders, &backup, &NoEmulator) {
        Ok(preview) => restore(&w.folders, &backup, &preview, &NoEmulator).is_err(),
        Err(_) => true,
    };
    assert!(refused);
    assert_eq!(fs::read(&w.copy).unwrap(), b"later progress");
}

impl World {
    fn ended(&self) -> Vec<Result<Made, String>> {
        session_ended(
            &self.folders,
            &self.game,
            &[],
            &NoEmulator,
            Duration::from_millis(1),
        )
    }
    fn use_drive(&mut self) -> PathBuf {
        let drive = self.game.with_file_name("drive");
        fs::create_dir(&drive).unwrap();
        self.folders.destination = Some(destination::choose(&drive, &[]).unwrap());
        drive
    }
}

#[test]
fn a_session_that_changed_progress_is_backed_up_and_one_that_did_not_is_not() {
    let w = World::new();
    let made = w.ended();
    assert_eq!(made.len(), 1);
    assert!(destination::is_automatic(
        &made[0].as_ref().unwrap().snapshot
    ));
    assert!(w.ended().is_empty(), "nothing changed since");
    let kept = w.kept();
    assert!(!kept.unsaved);
    let last = kept.last.last_success.unwrap();
    assert!(last.automatic && last.bytes > 0 && last.place == w.folders.snapshots);
    fs::write(&w.copy, b"more progress").unwrap();
    assert!(w.kept().unsaved);
    assert_eq!(w.ended().len(), 1);

    // Never played into: nothing to back up.
    let fresh = w.game.with_file_name("Fresh.crt");
    fs::write(&fresh, b"fresh").unwrap();
    play(&w.folders, &fresh).unwrap();
    let ended = |folders: &Folders| {
        session_ended(folders, &fresh, &[], &NoEmulator, Duration::from_millis(1))
    };
    assert!(ended(&w.folders).is_empty());
    // A save beside the game counts, and turning it off counts too.
    let save = play(&w.folders, &fresh).unwrap().with_extension("sav");
    fs::write(save, b"battery").unwrap();
    let off = Folders {
        automatic: false,
        ..w.folders.clone()
    };
    assert!(ended(&off).is_empty());
    assert_eq!(ended(&w.folders).len(), 1);
}

#[test]
fn only_the_oldest_automatic_backups_are_dropped() {
    let w = World::new();
    back_up(&w.folders, w.folder(), &NoEmulator).unwrap();
    for play in 0..6 {
        fs::write(&w.copy, format!("progress {play}")).unwrap();
        assert!(w.ended()[0].is_ok());
    }
    let backups = w.kept().backups;
    let (automatic, made): (Vec<_>, Vec<_>) = backups
        .iter()
        .partition(|b| destination::is_automatic(&b.snapshot));
    assert_eq!((automatic.len(), made.len()), (3, 1));
    let newest = automatic
        .iter()
        .max_by_key(|b| &b.snapshot.manifest.snapshot_id)
        .unwrap();
    assert_eq!(
        fs::read(newest.snapshot.storage_path.join("files/Game.crt")).unwrap(),
        b"progress 5"
    );
}

#[test]
fn backups_go_to_the_chosen_destination_and_stay_here_while_it_is_away() {
    let mut w = World::new();
    let drive = w.use_drive();
    let made = w.ended().remove(0).unwrap();
    assert!(made.snapshot.storage_path.starts_with(&drive) && made.instead.is_none());

    // Unplugged, leaving an empty mount point.
    let away = drive.with_file_name("away");
    fs::rename(&drive, &away).unwrap();
    fs::create_dir(&drive).unwrap();
    fs::write(&w.copy, b"while away").unwrap();
    play(&w.folders, &w.game).unwrap();
    let made = w.ended().remove(0).unwrap();
    assert!(made.snapshot.storage_path.starts_with(&w.folders.snapshots));
    assert!(made.instead.unwrap().contains("not connected"));
    assert_eq!(fs::read_dir(&drive).unwrap().count(), 0);
    let kept = w.kept();
    assert!(kept.last.problem.unwrap().contains("not available"));
    assert_eq!(kept.backups.len(), 1);

    // Back again: the progress made meanwhile goes there too.
    fs::remove_dir(&drive).unwrap();
    fs::rename(&away, &drive).unwrap();
    assert!(w.kept().unsaved);
    let made = w.ended().remove(0).unwrap();
    assert!(made.snapshot.storage_path.starts_with(&drive));
    assert_eq!(w.kept().last.problem, None);
    assert_eq!(w.kept().backups.len(), 3);
}

#[test]
fn a_destination_that_cannot_be_written_does_not_lose_the_backup() {
    let mut w = World::new();
    let drive = w.use_drive();
    // Something that is not a folder where the backups would go.
    fs::write(drive.join("EmuWiz save backups"), b"in the way").unwrap();
    let made = w.ended().remove(0).unwrap();
    assert!(made.snapshot.storage_path.starts_with(&w.folders.snapshots));
    assert!(made.instead.is_some());
}

#[test]
fn a_backup_on_another_drive_restores_with_the_game_copy_gone() {
    let mut w = World::new();
    w.use_drive();
    w.ended().remove(0).unwrap();
    // The whole EmuWiz data folder is lost.
    let data = w.folders.copies.parent().unwrap().to_path_buf();
    fs::remove_dir_all(&data).unwrap();
    fs::create_dir_all(&w.folders.copies).unwrap();
    let kept = w.kept();
    assert_eq!(kept.bytes, None);
    w.restore();
    assert_eq!(play(&w.folders, &w.game).unwrap(), w.copy);
    assert_eq!(fs::read(&w.copy).unwrap(), b"good progress");
}

#[test]
fn nothing_is_backed_up_twice_and_a_backup_asked_for_is_kept() {
    let w = World::new();
    let first = w.ended().remove(0).unwrap().snapshot;
    assert!(destination::is_automatic(&first));
    let again = back_up(&w.folders, w.folder(), &NoEmulator).unwrap();
    assert!(again.unchanged);
    assert_eq!(again.snapshot.storage_path, first.storage_path);
    assert_eq!(w.kept().backups.len(), 1);
    assert!(!destination::is_automatic(&first), "kept from now on");
    verify_snapshot(&first).unwrap();
    for play in 0..6 {
        fs::write(&w.copy, format!("progress {play}")).unwrap();
        assert!(w.ended()[0].is_ok());
    }
    assert!(first.storage_path.exists());
    // A damaged one is nothing to rely on.
    let newest = w.kept().backups[0].snapshot.clone();
    let inside = w.copy.strip_prefix(w.folder()).unwrap();
    fs::write(newest.storage_path.join("files").join(inside), b"damaged").unwrap();
    assert!(
        !back_up(&w.folders, w.folder(), &NoEmulator)
            .unwrap()
            .unchanged
    );
    // Nor is anything said about a game that is open.
    assert!(back_up(&w.folders, w.folder(), &EmulatorRuns).is_err());
}

#[test]
fn a_disk_that_is_too_full_is_said_so_and_costs_no_backup() {
    let w = World::new();
    let first = w.ended().remove(0).unwrap().snapshot;
    fs::write(&w.copy, b"later progress").unwrap();
    FREE.set(Some(3));
    let error = back_up(&w.folders, w.folder(), &NoEmulator).unwrap_err();
    assert!(error.contains("not enough free space"), "{error}");
    let ended = w.ended().remove(0).unwrap_err();
    assert!(ended.contains("not enough free space"));
    let kept = w.kept();
    assert_eq!(kept.backups.len(), 1);
    assert!(kept.unsaved && kept.last.problem.unwrap().contains("free space"));
    verify_snapshot(&first).unwrap();
    // Nor is a restore begun that could not keep what it replaces.
    let preview = preview(&w.folders, &first, &NoEmulator).unwrap();
    assert!(restore(&w.folders, &first, &preview, &NoEmulator).is_err());
    assert_eq!(fs::read(&w.copy).unwrap(), b"later progress");
    let left = fs::read_dir(first.storage_path.parent().unwrap()).unwrap();
    assert_eq!(left.count(), 1, "nothing half made is left");
    FREE.set(None);
    assert!(w.ended()[0].is_ok());
    assert_eq!(w.kept().last.problem, None);
}

#[test]
fn undoing_one_restore_after_another_loses_no_backup_either_needs() {
    let w = World::new();
    let pause = || std::thread::sleep(Duration::from_millis(1_100));
    let first = w.ended().remove(0).unwrap().snapshot;
    let mut needed = vec![first.clone()];
    pause();
    for play in ["second", "third"] {
        fs::write(&w.copy, play).unwrap();
        w.restore_of(&first);
        let backups = w.kept().backups.into_iter().map(|b| b.snapshot);
        let new: Vec<_> = backups
            .filter(|s| needed.iter().all(|n| n.storage_path != s.storage_path))
            .collect();
        needed.extend(new);
        pause();
    }
    assert_eq!(needed.len(), 3);
    for play in 0..6 {
        fs::write(&w.copy, format!("progress {play}")).unwrap();
        assert!(w.ended()[0].is_ok());
    }
    for backup in &needed {
        verify_snapshot(backup).unwrap();
    }
}

#[test]
fn the_backup_a_filled_up_restore_was_chosen_from_is_never_dropped() {
    let g = Disks::new();
    let folders = Folders {
        keep: 1,
        ..g.folders.clone()
    };
    let game = g.original(1);
    let ended =
        || session_ended(&folders, &game, &[], &NoEmulator, Duration::from_millis(1)).remove(0);
    g.save("first");
    let chosen = ended().unwrap().snapshot;
    assert!(destination::is_automatic(&chosen));
    std::thread::sleep(Duration::from_millis(1_100));
    g.add(3);
    g.save("second");
    let whole = to_restore(&folders, &chosen, &NoEmulator).unwrap();
    let reviewed = preview(&folders, &whole, &NoEmulator).unwrap();
    let journal = restore(&folders, &whole, &reviewed, &NoEmulator).unwrap();
    assert!(journal.snapshot_id.starts_with(WITH_ADDED));
    std::thread::sleep(Duration::from_millis(1_100));
    for play in 0..6 {
        g.save(&format!("progress {play}"));
        ended().unwrap();
        // Another preview does not take it away either.
        to_restore(&folders, &chosen, &NoEmulator).unwrap();
    }
    verify_snapshot(&chosen).unwrap();
    verify_snapshot(&whole).unwrap();
    // The chosen one, what was replaced, and the one kept.
    assert_eq!(g.kept(1).backups.len(), 3);

    // Where it came from cannot be told, or is not so: nothing is dropped.
    let from = whole.storage_path.join(FILLED_FROM);
    let half = &chosen.manifest.snapshot_id[..8];
    fs::write(&from, half).unwrap();
    for play in 6..9 {
        g.save(&format!("progress {play}"));
        ended().unwrap();
    }
    assert_eq!(g.kept(1).backups.len(), 6);
    fs::remove_file(&from).unwrap();
    for play in 9..12 {
        g.save(&format!("progress {play}"));
        ended().unwrap();
    }
    assert_eq!(g.kept(1).backups.len(), 9);
    verify_snapshot(&chosen).unwrap();
    g.untouched(3);
}

/// As if the clock had been `by` seconds off when `backup` was made.
fn date(backup: &SaveSnapshot, by: i64) {
    let manifest = backup.storage_path.join("manifest.json");
    let text = fs::read_to_string(&manifest).unwrap();
    let when = |seconds: u64| format!("\"snapshot_unix_seconds\": {seconds}");
    let seconds = backup.manifest.snapshot_unix_seconds;
    let moved = text.replace(
        &when(seconds),
        &when(seconds.checked_add_signed(by).unwrap()),
    );
    assert_ne!(text, moved);
    fs::write(&manifest, moved).unwrap();
}

#[test]
fn what_a_restore_replaced_is_kept_whatever_the_clock_says() {
    for (when_made, next_made) in [(-1_000, -500), (100_000, 0)] {
        let mut w = World::new();
        w.folders.keep = 1;
        let first = back_up(&w.folders, w.folder(), &NoEmulator)
            .unwrap()
            .snapshot;
        date(&first, -5_000);
        let as_listed = |s: &SaveSnapshot| {
            let listed = w.kept().backups.into_iter().map(|b| b.snapshot);
            listed
                .into_iter()
                .find(|l| l.storage_path == s.storage_path)
                .unwrap()
        };
        let first = as_listed(&first);
        fs::write(&w.copy, b"replaced").unwrap();
        let replaced = w.ended().remove(0).unwrap().snapshot;
        date(&replaced, when_made);
        let count = w.kept().backups.len();
        let journal = w.restore_of(&first);
        assert_eq!(w.kept().backups.len(), count, "it was backed up already");
        for play in 0..4 {
            fs::write(&w.copy, format!("progress {play}")).unwrap();
            let next = w.ended().remove(0).unwrap().snapshot;
            if play == 0 && next_made != 0 {
                date(&next, next_made);
            }
        }
        verify_snapshot(&replaced).unwrap();
        verify_snapshot(&first).unwrap();
        // The copy as it was restored can still be put back as it was.
        fs::write(&w.copy, b"good progress").unwrap();
        undo(&journal, &NoEmulator).unwrap();
        assert_eq!(fs::read(&w.copy).unwrap(), b"replaced");
    }
}

#[test]
fn one_undo_after_another_works_with_retention_between_the_restores() {
    let mut w = World::new();
    w.folders.keep = 1;
    let pause = || std::thread::sleep(Duration::from_millis(1_100));
    let first = back_up(&w.folders, w.folder(), &NoEmulator)
        .unwrap()
        .snapshot;
    fs::write(&w.copy, b"second").unwrap();
    // One the person made: an automatic one would be beyond the limit. Two of
    // those are not made within one second.
    pause();
    let second = back_up(&w.folders, w.folder(), &NoEmulator)
        .unwrap()
        .snapshot;
    pause();
    fs::write(&w.copy, b"third").unwrap();
    let one = w.restore_of(&first);
    // Retention runs, and the copy stays as the restore left it.
    assert!(w.ended()[0].is_ok());
    pause();
    let two = w.restore_of(&second);
    assert_eq!(fs::read(&w.copy).unwrap(), b"second");
    pause();
    for _ in 0..3 {
        assert!(w.ended().iter().all(Result::is_ok));
        pause();
    }
    let offered = w.kept().journal.unwrap();
    assert_eq!(offered.transaction_id, two.transaction_id);
    undo(&offered, &NoEmulator).unwrap();
    assert_eq!(fs::read(&w.copy).unwrap(), b"good progress");
    assert!(w.ended().iter().all(Result::is_ok));
    let offered = w.kept().journal.unwrap();
    assert_eq!(offered.transaction_id, one.transaction_id);
    undo(&offered, &NoEmulator).unwrap();
    assert_eq!(fs::read(&w.copy).unwrap(), b"third");
    assert!(w.kept().journal.is_none());
    assert_eq!(fs::read(&w.game).unwrap(), b"pristine");
}

#[test]
fn a_list_of_backups_that_was_cut_short_drops_none() {
    let w = World::new();
    let one = w.ended().remove(0).unwrap().snapshot;
    let many = vec![one; super::super::history::MAX_LISTED_SNAPSHOTS];
    assert!(protected(&w.folders, w.folder(), &many[..1]).is_some());
    assert!(protected(&w.folders, w.folder(), &many).is_none());
}

#[test]
fn too_little_space_for_a_restore_leaves_the_copy_as_it_is() {
    let g = Disks::new();
    g.save("first");
    let folder = g.kept(2).folder;
    let backup = back_up(&g.folders, &folder, &NoEmulator).unwrap().snapshot;
    g.add(3);
    g.save("second");
    FREE.set(Some(1));
    let saved = g.saved();
    let refused = to_restore(&g.folders, &backup, &NoEmulator);
    FREE.set(None);
    assert!(refused.unwrap_err().contains("not enough free space"));
    assert_eq!(g.saved(), saved);
    let left = fs::read_dir(&g.folders.snapshots).unwrap().flatten();
    assert!(
        left.into_iter()
            .all(|e| !e.file_name().to_string_lossy().starts_with(".emuwiz-whole"))
    );
}

#[test]
fn a_damaged_backup_is_made_again_and_takes_no_whole_ones_place() {
    let w = World::new();
    let first = w.ended().remove(0).unwrap().snapshot;
    let inside = w.copy.strip_prefix(w.folder()).unwrap().to_path_buf();
    let damage = |s: &SaveSnapshot| {
        fs::write(s.storage_path.join("files").join(&inside), b"damaged").unwrap();
    };
    damage(&first);
    assert!(w.kept().unsaved);
    let again = w.ended().remove(0).unwrap().snapshot;
    verify_snapshot(&again).unwrap();
    assert!(!w.kept().unsaved);
    // A restore backs up first what is only in a damaged one.
    fs::write(&w.copy, b"newer").unwrap();
    let newer = w.ended().remove(0).unwrap().snapshot;
    damage(&newer);
    w.restore_of(&again);
    let whole = w.kept().backups;
    assert!(whole.iter().any(|b| b.compatible()
        && fs::read(b.snapshot.storage_path.join("files").join(&inside)).unwrap() == b"newer"));
    for play in 0..6 {
        fs::write(&w.copy, format!("progress {play}")).unwrap();
        assert!(w.ended()[0].is_ok());
    }
    assert!(first.storage_path.exists() && newer.storage_path.exists());
}

#[test]
fn the_backup_just_made_is_kept_whatever_the_clock_says() {
    let mut w = World::new();
    w.folders.keep = 1;
    let earlier = w.ended().remove(0).unwrap().snapshot;
    let manifest = earlier.storage_path.join("manifest.json");
    let text = fs::read_to_string(&manifest).unwrap();
    let seconds = earlier.manifest.snapshot_unix_seconds;
    // Only when it was made: its id holds that second too.
    let when = |seconds: u64| format!("\"snapshot_unix_seconds\": {seconds}");
    let later = text.replace(&when(seconds), &when(seconds + 100_000));
    assert_ne!(text, later);
    fs::write(&manifest, later).unwrap();
    fs::write(&w.copy, b"after the clock went back").unwrap();
    let made = w.ended().remove(0).unwrap().snapshot;
    verify_snapshot(&made).unwrap();
    assert!(!earlier.storage_path.exists());
}

#[test]
fn nothing_is_backed_up_while_an_undo_is_at_work() {
    let w = World::new();
    let backup = w.ended().remove(0).unwrap().snapshot;
    fs::write(&w.copy, b"later").unwrap();
    let journal = w.restore_of(&backup);
    let busy = turn(&w.folders).unwrap();
    assert!(undo(&journal, &NoEmulator).is_err());
    drop(busy);
    undo(&journal, &NoEmulator).unwrap();
    assert_eq!(fs::read(&w.copy).unwrap(), b"later");
    drop(turn(&w.folders).unwrap());
}

#[test]
fn what_an_undo_has_to_do_with_is_never_dropped() {
    let w = World::new();
    let restored = w.ended().remove(0).unwrap().snapshot;
    fs::write(&w.copy, b"replaced progress").unwrap();
    let journal = w.restore_of(&restored);
    let replaced = w
        .kept()
        .backups
        .into_iter()
        .map(|b| b.snapshot)
        .find(|s| s.storage_path != restored.storage_path)
        .unwrap();
    // Later than the restore, as any play is.
    std::thread::sleep(Duration::from_millis(1_100));
    for play in 0..8 {
        fs::write(&w.copy, format!("progress {play}")).unwrap();
        assert!(w.ended()[0].is_ok());
    }
    for kept in [&restored, &replaced] {
        verify_snapshot(kept).unwrap();
    }
    assert_eq!(w.kept().backups.len(), 3 + 2);
    assert!(journal.journal_path.exists());
}

#[test]
fn fewer_are_kept_only_after_a_new_one_is_whole_and_the_unknown_is_kept() {
    let mut w = World::new();
    w.folders.keep = 10;
    for play in 0..8 {
        fs::write(&w.copy, format!("progress {play}")).unwrap();
        assert!(w.ended()[0].is_ok());
    }
    w.folders.keep = 3;
    assert!(w.ended().is_empty(), "nothing new: nothing is dropped");
    assert_eq!(w.kept().backups.len(), 8);
    let first = w.kept().backups.pop().unwrap().snapshot;

    // One that cannot be made drops none.
    fs::write(&w.copy, b"more").unwrap();
    FREE.set(Some(1));
    assert!(w.ended()[0].is_err());
    FREE.set(None);
    assert_eq!(w.kept().backups.len(), 8);

    // Nor does one while a restore's record cannot be read.
    fs::create_dir_all(&w.folders.journals).unwrap();
    let record = w.folders.journals.join("unreadable.json");
    fs::write(&record, b"{").unwrap();
    assert!(w.ended()[0].is_ok());
    assert_eq!(w.kept().backups.len(), 9);
    fs::remove_file(record).unwrap();

    // What does not say it is automatic is not.
    let unknown = first.storage_path.with_file_name("who-knows");
    fs::rename(&first.storage_path, &unknown).unwrap();
    let odd = first.storage_path.with_file_name("auto-no-manifest");
    fs::create_dir(&odd).unwrap();
    fs::write(&w.copy, b"yet more").unwrap();
    assert!(w.ended()[0].is_ok());
    assert!(unknown.exists() && odd.exists());
    let left = w.kept().backups;
    assert_eq!(left.len(), 3 + 1);
    let held = |path: &Path| {
        fs::read(
            path.join("files")
                .join(w.copy.strip_prefix(w.folder()).unwrap()),
        )
    };
    let newest = |b: &SnapshotHistoryEntry| held(&b.snapshot.storage_path).unwrap() == b"yet more";
    assert!(left.iter().any(newest));
}

#[test]
fn a_folder_that_is_not_in_use_is_neither_written_nor_read() {
    let mut w = World::new();
    let drive = w.use_drive();
    let there = w.ended().remove(0).unwrap().snapshot;
    assert!(there.storage_path.starts_with(&drive));
    let preview_there = preview(&w.folders, &there, &NoEmulator).unwrap();

    // What in_use() makes of the settings.
    w.folders.destination = None;
    // Nothing may be opened in it: not even found.
    fs::rename(&drive, drive.with_file_name("gone")).unwrap();
    fs::create_dir(&drive).unwrap();
    fs::write(&w.copy, b"later progress").unwrap();
    let made = w.ended().remove(0).unwrap();
    assert!(made.snapshot.storage_path.starts_with(&w.folders.snapshots));
    assert!(made.instead.is_none());
    back_up(&w.folders, w.folder(), &NoEmulator).unwrap();
    let kept = w.kept();
    assert_eq!((kept.backups.len(), kept.last.problem), (1, None));
    assert_eq!(fs::read_dir(&drive).unwrap().count(), 0);

    // A backup there is not restored through one that was found before.
    fs::remove_dir(&drive).unwrap();
    fs::rename(drive.with_file_name("gone"), &drive).unwrap();
    assert!(to_restore(&w.folders, &there, &NoEmulator).is_err());
    assert!(preview(&w.folders, &there, &NoEmulator).is_err());
    assert!(restore(&w.folders, &there, &preview_there, &NoEmulator).is_err());
    assert_eq!(fs::read(&w.copy).unwrap(), b"later progress");
    assert!(w.kept().journal.is_none());
    w.restore();
}

#[test]
fn progress_is_backed_up_before_a_restore_replaces_it() {
    let w = World::new();
    let backup = back_up(&w.folders, w.folder(), &NoEmulator)
        .unwrap()
        .snapshot;
    fs::write(&w.copy, b"later progress").unwrap();
    let preview = preview(&w.folders, &backup, &NoEmulator).unwrap();
    restore(&w.folders, &backup, &preview, &NoEmulator).unwrap();
    let kept = w.kept();
    assert!(kept.backups.iter().any(|b| {
        destination::is_automatic(&b.snapshot)
            && fs::read(b.snapshot.storage_path.join("files/Game.crt")).unwrap()
                == b"later progress"
    }));
}

/// A game on three loose disks, played once.
struct Disks {
    dir: tempfile::TempDir,
    folders: Folders,
}

impl Disks {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let disks = Self {
            folders: Folders {
                copies: data.join("game-working"),
                snapshots: data.join("snapshots"),
                journals: data.join("journals"),
                status: data.join("status"),
                destination: None,
                automatic: true,
                keep: 3,
            },
            dir,
        };
        fs::create_dir_all(&disks.folders.copies).unwrap();
        disks.add(1);
        disks.add(2);
        disks
    }
    fn original(&self, n: u8) -> PathBuf {
        self.dir.path().join(format!("Game (Disk {n}).d64"))
    }
    fn add(&self, n: u8) {
        fs::write(self.original(n), format!("original {n}")).unwrap();
        self.take_in(n);
    }
    /// A disk put beside the game after its copy was made reaches the copy
    /// only when the player adds it.
    fn take_in(&self, n: u8) {
        if n > 2 {
            crate::launch::game_working_copy::take_in_disks(
                &self.folders.copies,
                "Commodore 64",
                &self.original(1),
                &|_| Ok(Vec::new()),
                &[self.original(n)],
            )
            .unwrap();
        }
    }
    /// Where the emulator reads and writes the disks, in order.
    fn play(&self) -> Vec<PathBuf> {
        let game = self.original(1);
        let mut arguments = vec![game.clone().into_os_string()];
        crate::launch::game_working_copy::redirect_loose_disks(
            &self.folders.copies,
            &game,
            &mut arguments,
            &|_| Ok(Vec::new()),
        )
        .unwrap();
        fs::read_to_string(&arguments[0])
            .unwrap()
            .lines()
            .map(PathBuf::from)
            .collect()
    }
    fn save(&self, what: &str) {
        for disk in self.play() {
            fs::write(disk, what).unwrap();
        }
    }
    fn saved(&self) -> Vec<String> {
        let read = |disk: &PathBuf| fs::read_to_string(disk).unwrap();
        self.play().iter().map(read).collect()
    }
    fn kept(&self, n: u8) -> KeptCopy {
        let mut kept = for_game(&self.folders, &self.original(n), &[], &NoEmulator);
        assert_eq!(kept.len(), 1, "one game, one entry");
        kept.remove(0)
    }
    fn untouched(&self, upto: u8) {
        for n in 1..=upto {
            let now = fs::read_to_string(self.original(n)).unwrap();
            assert_eq!(now, format!("original {n}"));
        }
    }
}

#[test]
fn all_disks_of_a_game_are_backed_up_restored_and_undone_together() {
    let g = Disks::new();
    g.save("first");
    let kept = g.kept(2);
    assert_eq!(kept.disks, ["Game (Disk 1).d64", "Game (Disk 2).d64"]);
    let backup = back_up(&g.folders, &kept.folder, &NoEmulator)
        .unwrap()
        .snapshot;
    g.save("second");
    // A disk added after the backup, with progress of its own.
    g.add(3);
    g.save("third");
    assert_eq!(left_as_they_are(&backup), ["Game (Disk 3).d64"]);

    // Not while the game runs.
    assert!(to_restore(&g.folders, &backup, &EmulatorRuns).is_err());
    assert_eq!(g.saved(), ["third"; 3]);

    // The backup by itself would take disk 3 away.
    assert!(preview(&g.folders, &backup, &NoEmulator).is_err());
    let whole = to_restore(&g.folders, &backup, &NoEmulator).unwrap();
    let reviewed = preview(&g.folders, &whole, &NoEmulator).unwrap();
    assert!(reviewed.files_to_remove.is_empty());
    let journal = restore(&g.folders, &whole, &reviewed, &NoEmulator).unwrap();
    assert_eq!(g.saved(), ["first", "first", "third"]);
    // Previews do not pile up.
    for _ in 0..4 {
        to_restore(&g.folders, &backup, &NoEmulator).unwrap();
    }
    let filled = list_snapshots(&g.folders.snapshots).snapshots;
    // The last, the one before it, and what the restore that can be undone used.
    assert_eq!(filled.iter().filter(|s| is_filled_up(s)).count(), 3);
    assert!(
        filled
            .iter()
            .any(|s| s.manifest.snapshot_id == journal.snapshot_id)
    );
    // Still one entry, and what was filled up is not shown as a backup.
    let kept = g.kept(3);
    assert_eq!(kept.disks.len(), 3);
    assert!(kept.backups.iter().all(|b| { !is_filled_up(&b.snapshot) }));
    undo(&journal, &NoEmulator).unwrap();
    assert_eq!(g.saved(), ["third"; 3]);
    g.untouched(3);
}

#[test]
fn a_restore_that_fails_on_one_disk_changes_none() {
    use std::os::unix::fs::PermissionsExt;
    let g = Disks::new();
    g.save("first");
    let folder = g.kept(1).folder;
    let backup = back_up(&g.folders, &folder, &NoEmulator).unwrap().snapshot;
    g.save("second");
    // The disk that comes last cannot be put back; the first already was.
    let mut disks = g.play();
    disks.sort();
    let last = disks.last().unwrap().parent().unwrap().to_path_buf();
    let reviewed = preview(&g.folders, &backup, &NoEmulator).unwrap();
    fs::set_permissions(&last, fs::Permissions::from_mode(0o500)).unwrap();
    let failed = restore(&g.folders, &backup, &reviewed, &NoEmulator);
    fs::set_permissions(&last, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(failed.is_err());
    for disk in &disks {
        assert_eq!(fs::read_to_string(disk).unwrap(), "second");
    }
    // Nothing is in the way of playing, or of restoring it properly.
    assert_eq!(g.saved(), ["second"; 2]);
    let reviewed = preview(&g.folders, &backup, &NoEmulator).unwrap();
    restore(&g.folders, &backup, &reviewed, &NoEmulator).unwrap();
    assert_eq!(g.saved(), ["first"; 2]);
    g.untouched(2);
}

#[test]
fn a_save_disk_is_part_of_the_game_it_was_added_to() {
    let g = Disks::new();
    g.save("first");
    let before = back_up(&g.folders, &g.kept(1).folder, &NoEmulator).unwrap();
    let add = |name: &str, observer: &dyn QuiescenceProvider| {
        let none = &|_: &Path| Ok(Vec::new());
        let game = g.original(1);
        add_save_disk_with(&g.folders, &game, "Commodore 64", name, none, observer)
    };
    assert!(add("Saves", &EmulatorRuns).is_err());
    let disk = add("Saves", &NoEmulator).unwrap();
    assert_eq!(g.kept(2).disks.len(), 3);
    assert!(g.kept(2).unsaved, "the new disk is not in a backup yet");
    g.save("second");
    let folder = g.kept(1).folder;
    let with = make(&g.folders, &folder, Some("with-it".into()), &NoEmulator).unwrap();
    g.save("third");

    let put_back = |backup: &SaveSnapshot| {
        let whole = to_restore(&g.folders, backup, &NoEmulator).unwrap();
        let reviewed = preview(&g.folders, &whole, &NoEmulator).unwrap();
        restore(&g.folders, &whole, &reviewed, &NoEmulator).unwrap()
    };
    let journal = put_back(&with.snapshot);
    assert_eq!(g.saved(), ["second"; 3]);
    undo(&journal, &NoEmulator).unwrap();
    assert_eq!(g.saved(), ["third"; 3]);
    // A backup older than the disk does not take it away.
    assert_eq!(left_as_they_are(&before.snapshot), ["Saves.d64"]);
    put_back(&before.snapshot);
    assert_eq!(g.saved(), ["first", "first", "third"]);
    assert!(disk.is_file());
    // Gone altogether, the copy comes back with it.
    fs::rename(&g.kept(1).folder, g.dir.path().join("lost")).unwrap();
    put_back(&with.snapshot);
    assert_eq!(fs::read_to_string(&disk).unwrap(), "second");
    assert_eq!(g.saved(), ["second"; 3]);
    g.untouched(2);
}

/// The lock a restore that is finished, or never began, left behind.
fn leave_lock(folder: &Path, text: &str, seconds_ago: u64) -> PathBuf {
    let lock = super::super::tree_restore::lock_path_for(folder);
    fs::write(&lock, text).unwrap();
    let then = std::time::SystemTime::now() - Duration::from_secs(seconds_ago);
    let file = fs::File::options().write(true).open(&lock).unwrap();
    file.set_modified(then).unwrap();
    lock
}

#[test]
fn a_stop_between_the_last_record_and_the_lock_leaves_nothing_stuck() {
    let w = World::new();
    back_up(&w.folders, w.folder(), &NoEmulator).unwrap();
    fs::write(&w.copy, b"later progress").unwrap();
    let journal = w.restore();
    // Restored: played, undone and restored again in spite of the lock.
    let lock = leave_lock(w.folder(), &journal.transaction_id, 0);
    play(&w.folders, &w.game).unwrap();
    assert!(!lock.exists());
    leave_lock(w.folder(), &journal.transaction_id, 0);
    undo(&journal, &NoEmulator).unwrap();
    assert_eq!(fs::read(&w.copy).unwrap(), b"later progress");
    // Undone.
    leave_lock(w.folder(), &journal.transaction_id, 0);
    play(&w.folders, &w.game).unwrap();
    leave_lock(w.folder(), &journal.transaction_id, 0);
    w.restore();
    // Stopped before it recorded anything. One that may be under way waits.
    for text in ["", "tree-restore-1-1-1"] {
        let lock = leave_lock(w.folder(), text, 5);
        assert!(play(&w.folders, &w.game).is_err());
        assert!(lock.exists());
        leave_lock(w.folder(), text, 120);
        play(&w.folders, &w.game).unwrap();
        assert!(!lock.exists());
    }
    // One that never finished is not played, however old.
    let mut open = journal.clone();
    open.status = TreeRestoreStatus::Publishing;
    fs::write(&open.journal_path, serde_json::to_vec(&open).unwrap()).unwrap();
    for owner in [open.transaction_id.as_str(), ""] {
        let lock = leave_lock(w.folder(), owner, 9_999);
        assert!(play(&w.folders, &w.game).is_err());
        assert!(lock.exists());
    }
}

#[test]
fn a_restore_of_a_lost_copy_that_stopped_before_its_first_file_is_settled() {
    let w = World::new();
    back_up(&w.folders, w.folder(), &NoEmulator).unwrap();
    fs::rename(w.folder(), w.folder().with_file_name("lost")).unwrap();
    let journal = w.restore();
    undo(&journal, &NoEmulator).unwrap();
    let mut open = journal.clone();
    open.status = TreeRestoreStatus::Publishing;
    fs::write(&open.journal_path, serde_json::to_vec(&open).unwrap()).unwrap();
    let lock = leave_lock(w.folder(), &open.transaction_id, 0);
    fs::create_dir(w.folder()).unwrap();
    assert!(play(&w.folders, &w.game).unwrap_err().contains("restore"));
    assert_eq!(fs::read_dir(w.folder()).unwrap().count(), 0);
    let kept = w.kept();
    assert!(kept.unfinished());
    undo(&kept.journal.unwrap(), &NoEmulator).unwrap();
    assert!(!lock.exists());
    play(&w.folders, &w.game).unwrap();
}

#[test]
fn what_emuwiz_keeps_with_a_disk_is_not_progress() {
    let g = Disks::new();
    g.play();
    let ended = || {
        session_ended(
            &g.folders,
            &g.original(1),
            &[],
            &NoEmulator,
            Duration::from_millis(1),
        )
    };
    assert!(!g.kept(1).unsaved);
    assert!(ended().is_empty(), "never saved onto");
    g.save("first");
    assert_eq!(ended().len(), 1);
}

#[test]
fn a_disk_with_the_bytes_of_one_that_is_backed_up_is_still_one_added_since() {
    let g = Disks::new();
    g.save("first");
    let folder = g.kept(1).folder;
    let backup = back_up(&g.folders, &folder, &NoEmulator).unwrap().snapshot;
    fs::copy(g.original(2), g.original(3)).unwrap();
    g.take_in(3);
    g.save("third");
    assert_eq!(left_as_they_are(&backup), ["Game (Disk 3).d64"]);
    let whole = to_restore(&g.folders, &backup, &NoEmulator).unwrap();
    let reviewed = preview(&g.folders, &whole, &NoEmulator).unwrap();
    restore(&g.folders, &whole, &reviewed, &NoEmulator).unwrap();
    assert_eq!(g.saved(), ["first", "first", "third"]);
}

#[test]
fn a_lock_somebody_works_under_is_never_cleared() {
    use std::os::fd::AsRawFd;
    let w = World::new();
    back_up(&w.folders, w.folder(), &NoEmulator).unwrap();
    fs::write(&w.copy, b"later progress").unwrap();
    let journal = w.restore();
    let lock = leave_lock(w.folder(), &journal.transaction_id, 9_999);
    let working = fs::File::open(&lock).unwrap();
    assert_eq!(
        unsafe { libc::flock(working.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        0
    );
    assert!(play(&w.folders, &w.game).is_err());
    assert!(undo(&journal, &NoEmulator).is_err());
    assert!(lock.exists());
    drop(working);
    play(&w.folders, &w.game).unwrap();
    undo(&journal, &NoEmulator).unwrap();
    assert_eq!(fs::read(&w.copy).unwrap(), b"later progress");
}

/// Another folder with a game that shares disk 2.
fn other_version(g: &Disks, disk_1: &str) -> PathBuf {
    let other = g.dir.path().join("Other version");
    fs::create_dir(&other).unwrap();
    fs::write(other.join("Game (Disk 1).d64"), disk_1).unwrap();
    fs::copy(g.original(2), other.join("Game (Disk 2).d64")).unwrap();
    other
}

fn played(g: &Disks, game: &Path) -> Vec<PathBuf> {
    let mut arguments = vec![game.as_os_str().to_owned()];
    crate::launch::game_working_copy::redirect_loose_disks(
        &g.folders.copies,
        game,
        &mut arguments,
        &|_| Ok(Vec::new()),
    )
    .unwrap();
    let list = fs::read_to_string(&arguments[0]).unwrap();
    list.lines().map(PathBuf::from).collect()
}

#[test]
fn two_versions_that_share_a_disk_keep_their_progress_apart() {
    // Started from either disk, the first time too.
    for first in [1, 2] {
        let g = Disks::new();
        let other = other_version(&g, "another disk 1");
        for disk in played(&g, &g.original(first)) {
            fs::write(disk, "first version").unwrap();
        }
        for start in [first, 1, 2] {
            let game = other.join(format!("Game (Disk {start}).d64"));
            for disk in played(&g, &game) {
                let text = fs::read_to_string(&disk).unwrap();
                assert!(!text.contains("first"), "{}", disk.display());
                fs::write(disk, "second version").unwrap();
            }
            for disk in played(&g, &game) {
                assert_eq!(fs::read_to_string(disk).unwrap(), "second version");
            }
            fs::write(&played(&g, &game)[0], "second version").unwrap();
        }
        assert_eq!(g.saved(), ["first version"; 2]);
        assert_eq!(g.kept(1).disks.len(), 2);
    }
}

#[test]
fn a_disk_copied_again_leaves_no_progress_behind() {
    let g = Disks::new();
    let other = other_version(&g, "original 1");
    g.save("progress");
    let game = other.join("Game (Disk 1).d64");
    // The same game in two places has one copy.
    assert_eq!(played(&g, &game), g.play());
    fs::write(&game, "copied better").unwrap();
    // Not in the copy: refused, until the player adds it (owner 2026-12-03:
    // through the one step that adds found disks, then played).
    let mut arguments = vec![game.as_os_str().to_owned()];
    let refused = crate::launch::game_working_copy::redirect_loose_disks(
        &g.folders.copies,
        &game,
        &mut arguments,
        &|_| Ok(Vec::new()),
    );
    assert_eq!(
        refused.unwrap_err(),
        crate::launch::game_working_copy::NOT_IN_COPY
    );
    let added = add_found_disks_with(
        &g.folders,
        &game,
        "Commodore 64",
        std::slice::from_ref(&game),
        &|_| Vec::new(),
        true,
        &|_| Ok(Vec::new()),
        &NoEmulator,
    )
    .unwrap();
    assert_eq!(added.names(), ["Game (Disk 1).d64"]);
    let disks = played(&g, &game);
    let text: Vec<_> = disks
        .iter()
        .map(|d| fs::read_to_string(d).unwrap())
        .collect();
    assert_eq!(text, ["copied better", "progress"]);
}

/// Codex review on #599: a disk added since the backup is copied from the
/// live copy. Nothing may run before the copy, and a disk that changes while
/// it is copied is refused instead of being kept with half-written bytes.
#[test]
fn an_added_disk_that_changes_while_copied_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let live = dir.path().join("live");
    let whole = dir.path().join("whole");
    std::fs::create_dir_all(&live).unwrap();
    std::fs::write(live.join("Disk 3.d64"), b"before").unwrap();
    let inside = Path::new("Disk 3.d64");
    let steady = |from: &Path, to: &Path| std::fs::copy(from, to);
    copy_steady(&live, inside, &whole, &steady).unwrap();
    assert_eq!(std::fs::read(whole.join(inside)).unwrap(), b"before");
    let written_meanwhile = |from: &Path, to: &Path| {
        let copied = std::fs::copy(from, to)?;
        std::fs::write(from, b"written during the copy")?;
        Ok(copied)
    };
    let refused = copy_steady(&live, inside, &whole, &written_meanwhile).unwrap_err();
    assert!(
        refused.contains("changed while it was being copied"),
        "{refused}"
    );
}

/// Running, and notes whether anything had been put together when first asked.
struct RunsAndWatches {
    snapshots: PathBuf,
    copied_first: std::cell::Cell<Option<bool>>,
}
impl QuiescenceProvider for RunsAndWatches {
    fn observe(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
        if self.copied_first.get().is_none() {
            let copied = std::fs::read_dir(&self.snapshots)
                .into_iter()
                .flatten()
                .flatten()
                .any(|e| {
                    e.file_name()
                        .to_string_lossy()
                        .starts_with(".emuwiz-whole-")
                });
            self.copied_first.set(Some(copied));
        }
        EmulatorQuiescence::Running
    }
}

#[test]
fn nothing_is_copied_while_the_game_runs() {
    let g = Disks::new();
    g.save("first");
    let kept = g.kept(2);
    let backup = back_up(&g.folders, &kept.folder, &NoEmulator)
        .unwrap()
        .snapshot;
    // A disk added after the backup, by the player.
    g.add(3);
    g.save("second");
    assert_eq!(left_as_they_are(&backup), ["Game (Disk 3).d64"]);
    let watch = RunsAndWatches {
        snapshots: g.folders.snapshots.clone(),
        copied_first: Default::default(),
    };
    assert!(to_restore(&g.folders, &backup, &watch).is_err());
    assert_eq!(watch.copied_first.get(), Some(false));
}

/// Records which emulators the scan was asked about; `running` runs.
struct Asked {
    running: &'static str,
    asked: std::cell::RefCell<Vec<String>>,
}
impl QuiescenceProvider for Asked {
    fn observe(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
        EmulatorQuiescence::Unknown
    }
    fn observe_under_card_lease(
        &self,
        binding: &DirectorySaveBinding,
        _: &CardWriteLease,
    ) -> EmulatorQuiescence {
        self.asked.borrow_mut().push(binding.emulator.clone());
        if binding.emulator == self.running {
            EmulatorQuiescence::Running
        } else {
            EmulatorQuiescence::Closed
        }
    }
}

/// Acceptance with the installed FS-UAE (owner 2026-12-05, process identity):
/// while a real FS-UAE runs, with the kept disk in a drive or not, Backup and
/// Restore of that kept disk are refused and the disk is unchanged; once
/// FS-UAE has closed, Restore and Undo work normally. Uses the production
/// process scan. Run by name with `--ignored` inside a scratch sandbox with
/// a display; it starts FS-UAE.
#[test]
#[ignore = "starts the installed FS-UAE; run by hand in a scratch sandbox"]
fn kept_disk_restore_waits_for_a_real_fs_uae_to_close() {
    use crate::memory_card_inventory::restore_guard::ProcScanQuiescence;
    let real = ProcScanQuiescence::new();
    for inserted in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let folders = Folders {
            copies: data.join("game-working"),
            snapshots: data.join("snapshots"),
            journals: data.join("kept-copy-restores"),
            status: data.join("kept-copy-backups"),
            destination: None,
            automatic: true,
            keep: 3,
        };
        fs::create_dir_all(&data).unwrap();
        let game = dir.path().join("Game.adf");
        fs::write(&game, vec![0_u8; 901_120]).unwrap();
        let copy = play(&folders, &game).unwrap();
        let mut good = vec![0_u8; 901_120];
        good[..13].copy_from_slice(b"good progress");
        fs::write(&copy, &good).unwrap();
        let folder = copy.parent().unwrap().to_path_buf();
        let backup = back_up(&folders, &folder, &real).unwrap().snapshot;
        let mut later = good.clone();
        later[..14].copy_from_slice(b"later progress");
        fs::write(&copy, &later).unwrap();

        // Another system's kept disk, which FS-UAE cannot have in a drive.
        let other = dir.path().join("Other.d64");
        fs::write(&other, vec![1_u8; 174_848]).unwrap();
        let other = play(&folders, &other).unwrap();
        fs::write(&other, vec![2_u8; 174_848]).unwrap();
        let other = other.parent().unwrap().to_path_buf();

        let mut command = std::process::Command::new("fs-uae");
        command
            .arg("--fullscreen=0")
            .arg("--writable_floppy_images=1");
        if inserted {
            command.arg(format!("--floppy_drive_0={}", copy.display()));
        }
        let log = fs::File::create(dir.path().join("fs-uae.log")).unwrap();
        let mut emulator = command
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .expect("fs-uae starts");
        std::thread::sleep(Duration::from_secs(10));
        assert!(emulator.try_wait().unwrap().is_none(), "FS-UAE is running");
        let while_running = back_up(&folders, &folder, &real).map(|_| ());
        let offered = preview(&folders, &backup, &real).is_ok_and(|p| p.ready());
        println!(
            "inserted={inserted}: while FS-UAE runs: backup {while_running:?}, restore offered={offered}"
        );
        let unchanged = fs::read(&copy).unwrap() == later;
        let why = in_use_why(&folder, &real);
        let unrelated = back_up(&folders, &other, &real).map(|_| ());
        println!(
            "inserted={inserted}: said: {why:?}; unrelated Commodore disk backup {unrelated:?}"
        );
        emulator.kill().unwrap();
        emulator.wait().unwrap();
        assert!(
            while_running.is_err(),
            "inserted={inserted}: backup refused"
        );
        assert!(!offered, "inserted={inserted}: restore refused");
        assert!(unchanged, "inserted={inserted}: the kept disk is unchanged");
        assert!(why.is_some(), "inserted={inserted}: the player is told why");
        assert!(unrelated.is_ok(), "inserted={inserted}: {unrelated:?}");

        let ready = preview(&folders, &backup, &real).unwrap();
        assert!(ready.ready(), "inserted={inserted}: {:?}", ready.refusals);
        let journal = restore(&folders, &backup, &ready, &real).unwrap();
        assert_eq!(fs::read(&copy).unwrap(), good, "inserted={inserted}");
        undo(&journal, &real).unwrap();
        assert_eq!(fs::read(&copy).unwrap(), later, "inserted={inserted}");
        println!("inserted={inserted}: after FS-UAE closed: restore and Undo applied");
    }
}

/// Says one emulator runs and every other is closed.
struct Runs(&'static str);
impl QuiescenceProvider for Runs {
    fn observe(&self, binding: &DirectorySaveBinding) -> EmulatorQuiescence {
        if binding.emulator.eq_ignore_ascii_case(self.0) {
            EmulatorQuiescence::Running
        } else {
            EmulatorQuiescence::Closed
        }
    }
}

/// Owner instruction on process identity (2026-12-05): a kept disk that is
/// not inserted is open in nobody, so only the process scan can tell that
/// its emulator runs. Every emulator recorded for the folder is asked about.
#[test]
fn a_kept_disk_is_in_use_while_any_emulator_that_played_it_runs_even_with_the_disk_not_inserted() {
    let _serial = crate::launch::execution::tests::staging_serial();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("game-working");
    let row = dir.path().join("Game.atr");
    fs::write(&row, [0x41; 2048]).unwrap();
    let history: crate::launch::game_working_copy::History = &|_| Ok(Vec::new());
    let keep = |emulator: &str| {
        crate::launch::game_working_copy::keep_disk_for_row(&root, &row, &row, emulator, history)
            .unwrap()
    };
    let kept = keep("Atari800");
    keep("Amiberry");

    // Nothing has the disk open. Atari800 runs: in use.
    let scan = Asked {
        running: "Atari800",
        asked: Default::default(),
    };
    assert_eq!(
        folder_in_use(&kept.folder, &scan, &LeasePatience::whole_job()),
        EmulatorQuiescence::Running
    );
    // An emulator that never played this folder is not asked about; all
    // that did are, when none of them runs.
    let quiet = Asked {
        running: "Caprice32",
        asked: Default::default(),
    };
    assert_eq!(
        folder_in_use(&kept.folder, &quiet, &LeasePatience::whole_job()),
        EmulatorQuiescence::Closed
    );
    assert_eq!(
        *quiet.asked.borrow(),
        ["RetroArch", "VICE", "fs-uae", "Atari800", "Amiberry"]
    );
    // An answer of "cannot tell" for one of them is never "closed".
    struct CannotTellAmiberry;
    impl QuiescenceProvider for CannotTellAmiberry {
        fn observe(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
            EmulatorQuiescence::Unknown
        }
        fn observe_under_card_lease(
            &self,
            binding: &DirectorySaveBinding,
            _: &CardWriteLease,
        ) -> EmulatorQuiescence {
            if binding.emulator == "Amiberry" {
                EmulatorQuiescence::Unknown
            } else {
                EmulatorQuiescence::Closed
            }
        }
    }
    assert_eq!(
        folder_in_use(
            &kept.folder,
            &CannotTellAmiberry,
            &LeasePatience::whole_job()
        ),
        EmulatorQuiescence::Unknown
    );
}

/// Owner 2026-12-05: a running emulator keeps the kept disks it could be
/// playing from being backed up or restored, and no others. FS-UAE does not
/// hold up a Commodore disk nor VICE an Amiga one; a disk whose emulator
/// cannot be told is still refused; RetroArch, whose game is not known
/// here, holds up every one. The player is told which emulator and why.
#[test]
fn a_running_emulator_keeps_only_the_kept_disks_it_could_be_playing() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let folders = Folders {
        copies: data.join("game-working"),
        snapshots: data.join("snapshots"),
        journals: data.join("kept-copy-restores"),
        status: data.join("kept-copy-backups"),
        destination: None,
        automatic: true,
        keep: 3,
    };
    fs::create_dir_all(&data).unwrap();
    let kept = |name: &str, byte: u8| {
        let game = dir.path().join(name);
        fs::write(&game, vec![byte; 4096]).unwrap();
        let copy = play(&folders, &game).unwrap();
        fs::write(&copy, vec![byte + 1; 4096]).unwrap();
        copy.parent().unwrap().to_path_buf()
    };
    let amiga = kept("Amiga Game.adf", 10);
    let commodore = kept("Commodore Game.d64", 20);
    let unknown = kept("Other Game.dsk", 30);
    let free = |folder: &Path, runs: &'static str| {
        let observer = Runs(runs);
        let why = in_use_why(folder, &observer);
        let backed_up = back_up(&folders, folder, &observer).is_ok();
        assert_eq!(why.is_none(), backed_up, "{runs}: {why:?}");
        why
    };
    // FS-UAE runs: its own kind is protected, the Commodore disk is free.
    let why = free(&amiga, "fs-uae").expect("the Amiga disk is protected");
    assert!(
        why.contains("FS-UAE is running") && why.contains("only FS-UAE plays"),
        "{why}"
    );
    assert_eq!(free(&commodore, "fs-uae"), None);
    // VICE runs: the other way round.
    let why = free(&commodore, "VICE").expect("the Commodore disk is protected");
    assert!(
        why.contains("VICE is running") && why.contains("only VICE plays"),
        "{why}"
    );
    assert_eq!(free(&amiga, "VICE"), None);
    // A disk whose emulator cannot be told is refused by either, and says so.
    for runs in ["fs-uae", "VICE"] {
        let why = free(&unknown, runs).expect("refused when ownership is not known");
        assert!(why.contains("cannot tell which emulator"), "{why}");
    }
    // RetroArch plays every kind: all are protected, and it is named.
    for folder in [&amiga, &commodore, &unknown] {
        let why = free(folder, "RetroArch").expect("protected from RetroArch");
        assert!(why.contains("RetroArch is running"), "{why}");
    }
    // Nothing runs: all free.
    for folder in [&amiga, &commodore, &unknown] {
        assert_eq!(free(folder, "nothing"), None);
    }
}

/// A stand-in for `/proc` holding these processes (pid, name, command line).
fn fake_proc(
    dir: &Path,
    name: &str,
    processes: &[(&str, &str, &[u8])],
) -> crate::memory_card_inventory::restore_guard::ProcScanQuiescence {
    let root = dir.join(name);
    fs::create_dir_all(&root).unwrap();
    for (pid, comm, cmdline) in processes {
        let base = root.join(pid);
        fs::create_dir_all(base.join("fd")).unwrap();
        fs::write(base.join("comm"), format!("{comm}\n")).unwrap();
        fs::write(base.join("cmdline"), cmdline).unwrap();
        fs::write(base.join("status"), "State:\tS (sleeping)\n").unwrap();
    }
    crate::memory_card_inventory::restore_guard::ProcScanQuiescence::with_root(root)
}

/// Review of #780: with the production process scan (over a stand-in
/// `/proc`), an FS-UAE that runs WITHOUT the kept Amiga disk open refuses
/// its Backup, restore preview, Restore and Undo and leaves it unchanged;
/// once FS-UAE has gone, each works. A Commodore disk is not held up.
#[test]
fn fs_uae_running_without_the_kept_disk_open_still_refuses_until_it_closes() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let folders = Folders {
        copies: data.join("game-working"),
        snapshots: data.join("snapshots"),
        journals: data.join("kept-copy-restores"),
        status: data.join("kept-copy-backups"),
        destination: None,
        automatic: true,
        keep: 3,
    };
    fs::create_dir_all(&data).unwrap();
    // Each game has its own bytes: kept folders are named by content.
    let kept = |name: &str| {
        let game = dir.path().join(name);
        fs::write(&game, format!("{name} as it came")).unwrap();
        play(&folders, &game).unwrap()
    };
    let amiga = kept("Amiga Game.adf");
    let commodore = kept("Commodore Game.d64");
    let folder = amiga.parent().unwrap().to_path_buf();
    let gone = fake_proc(dir.path(), "gone", &[("30", "bash", b"bash\0")]);
    let running = fake_proc(
        dir.path(),
        "running",
        &[("31", "fs-uae", b"/usr/bin/fs-uae\0--fullscreen=0\0")],
    );

    fs::write(&amiga, b"good progress").unwrap();
    let backup = back_up(&folders, &folder, &gone).unwrap().snapshot;
    fs::write(&amiga, b"later progress").unwrap();

    // Running, the disk in no drive: nothing is copied or put back.
    let refused = back_up(&folders, &folder, &running).unwrap_err();
    assert!(refused.contains("FS-UAE is running"), "{refused}");
    assert!(!preview(&folders, &backup, &running).is_ok_and(|p| p.ready()));
    let reviewed = preview(&folders, &backup, &gone).unwrap();
    assert!(reviewed.ready(), "{:?}", reviewed.refusals);
    restore(&folders, &backup, &reviewed, &running).unwrap_err();
    assert_eq!(fs::read(&amiga).unwrap(), b"later progress");
    // Another system's kept disk is not FS-UAE's to hold.
    back_up(&folders, commodore.parent().unwrap(), &running).unwrap();

    // Gone: Restore works; Undo is refused while it runs again, then works.
    let reviewed = preview(&folders, &backup, &gone).unwrap();
    let journal = restore(&folders, &backup, &reviewed, &gone).unwrap();
    assert_eq!(fs::read(&amiga).unwrap(), b"good progress");
    assert!(undo(&journal, &running).is_err());
    assert_eq!(fs::read(&amiga).unwrap(), b"good progress");
    undo(&journal, &gone).unwrap();
    assert_eq!(fs::read(&amiga).unwrap(), b"later progress");
}
