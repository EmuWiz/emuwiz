use super::*;
use crate::launch::game_working_copy::redirect_loose_disks;
use crate::memory_card_inventory::restore_guard::CardWriteLease;
use crate::save_snapshots::tree_restore::safety::DirectorySaveBinding;
use std::ffi::OsString;
use std::fs;

const C64: &str = "Commodore 64";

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

const NO_HISTORY: History = &|_| Ok(Vec::new());
const NO_DAT: DatMatches = &|_| Vec::new();

struct World {
    dir: tempfile::TempDir,
    folders: Folders,
}

impl World {
    /// A two-disk game played once, so it has a private copy with progress;
    /// then its third disk put beside it.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        fs::create_dir_all(&data).unwrap();
        let world = Self {
            folders: Folders {
                copies: data.join("game-working"),
                snapshots: data.join("snapshots"),
                journals: data.join("kept-copy-restores"),
                status: data.join("kept-copy-backups"),
                destination: None,
                automatic: true,
                keep: 3,
            },
            dir,
        };
        fs::write(world.disk(1), "disk 1").unwrap();
        fs::write(world.disk(2), "disk 2").unwrap();
        fs::write(world.played(&world.disk(1))[0].clone(), "saved on disk 1").unwrap();
        fs::write(world.disk(3), "disk 3").unwrap();
        world
    }
    /// Named as one game.
    fn disk(&self, n: u8) -> PathBuf {
        self.dir.path().join(format!("Game (Disk {n}).d64"))
    }
    fn trinity(&self, side: &str) -> PathBuf {
        self.dir.path().join(format!("Trinity (Side {side}).d64"))
    }
    /// The disks the emulator is given, in order.
    fn played(&self, disk: &Path) -> Vec<PathBuf> {
        let mut arguments = vec![OsString::from(disk)];
        let started =
            redirect_loose_disks(&self.folders.copies, disk, &mut arguments, NO_HISTORY).unwrap();
        if started.extension().is_some_and(|x| x == "m3u") {
            let list = fs::read_to_string(started).unwrap();
            list.lines().map(PathBuf::from).collect()
        } else {
            vec![started]
        }
    }
    fn found(&self, game: &Path, dat: DatMatches, by_name: bool) -> Vec<FoundDisk> {
        disks_found_with(&self.folders, game, C64, dat, by_name, NO_HISTORY).unwrap()
    }
    fn add_to(
        &self,
        game: &Path,
        disk: &Path,
        dat: DatMatches,
        by_name: bool,
        observer: &dyn QuiescenceProvider,
    ) -> Result<AddedDisks, String> {
        add_found_disks_with(
            &self.folders,
            game,
            C64,
            &[disk.to_path_buf()],
            dat,
            by_name,
            NO_HISTORY,
            observer,
        )
    }
    fn add(&self, dat: DatMatches, by_name: bool) -> Result<AddedDisks, String> {
        self.add_to(&self.disk(1), &self.disk(3), dat, by_name, &NoEmulator)
    }
    /// The names of the disks in every private copy.
    fn copies(&self) -> Vec<String> {
        let mut names: Vec<String> = listing(std::slice::from_ref(&self.folders.copies))
            .unwrap()
            .into_iter()
            .filter(|p| p.extension().is_some_and(|x| x == "d64") && p.is_file())
            .filter(|p| !fs::symlink_metadata(p).unwrap().is_symlink())
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
    fn to_undo(&self, game: &Path) -> Option<AddedDisks> {
        newest(&self.folders, game, NO_HISTORY)
    }
}

fn matched(game: &str) -> ViewDatMatch {
    ViewDatMatch {
        source_id: "tosec-c64".into(),
        canonical_name: Some(game.into()),
        rom_name: None,
        region: None,
        revision: None,
        matched_hash: None,
        lists: Vec::new(),
    }
}

#[test]
fn a_disk_put_beside_a_game_later_is_never_taken_into_its_copy_by_itself() {
    let world = World::new();
    assert_eq!(world.played(&world.disk(1)).len(), 2);
    assert_eq!(world.played(&world.disk(2)).len(), 2);
    assert_eq!(world.copies(), ["Game (Disk 1).d64", "Game (Disk 2).d64"]);
    assert_eq!(world.found(&world.disk(1), NO_DAT, true).len(), 1);
    // Started from it: refused, with where it is offered. Nothing was copied.
    let mut arguments = vec![OsString::from(world.disk(3))];
    let refused = redirect_loose_disks(
        &world.folders.copies,
        &world.disk(3),
        &mut arguments,
        NO_HISTORY,
    );
    assert_eq!(refused.unwrap_err(), game_working_copy::NOT_IN_COPY);
    assert_eq!(world.copies().len(), 2);
}

/// Owner decision 2026-12-03: a game started from a disk not in its copy is
/// added by the same step as on the Saves page (it is found from that disk
/// too), backed up first and recorded for Undo; then it plays, with nothing
/// else in the copy changed.
#[test]
fn a_game_started_from_a_new_disk_plays_once_that_disk_is_added_and_undo_takes_it_back() {
    let world = World::new();
    let started = world.disk(3);
    let found = world.found(&started, NO_DAT, true);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].disk, started);
    assert_eq!(found[0].found_by, FoundBy::Name);
    // Found by name alone, it is not added unless such disks are offered.
    let refused = world.add_to(&started, &started, NO_DAT, false, &NoEmulator);
    assert!(refused.unwrap_err().contains("no longer the ones offered"));
    let added = world
        .add_to(&started, &started, NO_DAT, true, &NoEmulator)
        .unwrap();
    assert!(fs::read_dir(&world.folders.snapshots).unwrap().count() > 0);
    let played = world.played(&started);
    assert_eq!(played.len(), 3);
    assert!(played[0].ends_with("Game (Disk 3).d64"), "{played:?}");
    let first = world.played(&world.disk(1))[0].clone();
    assert_eq!(fs::read_to_string(first).unwrap(), "saved on disk 1");
    undo_added_disks(&world.folders, &added, &NoEmulator).unwrap();
    assert_eq!(world.copies().len(), 2);
}

#[test]
fn only_a_disk_a_dat_matches_to_the_same_game_is_called_verified() {
    let world = World::new();
    let (one, three) = (world.disk(1), world.disk(3));
    let dat = move |path: &Path| {
        if path == one || path == three {
            vec![matched("Game (1986)(Acme)")]
        } else {
            Vec::new()
        }
    };
    let found = world.found(&world.disk(1), &dat, false);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].name, "Game (Disk 3).d64");
    assert_eq!(found[0].bytes, 6);
    assert!(found[0].offered && found[0].named_with_game);
    assert!(
        found[0].found_by.said().starts_with("verified"),
        "{found:?}"
    );
    // Each matched to another game of the catalogue: found by name only.
    let other = |path: &Path| vec![matched(&path.display().to_string())];
    let by_name = world.found(&world.disk(1), &other, false);
    assert_eq!(by_name[0].found_by, FoundBy::Name);
    assert_eq!(
        by_name[0].found_by.said(),
        "found beside the game by its name"
    );
    assert!(!by_name[0].found_by.said().contains("verified"));
    // Offered only while the policy allows disks found by name.
    assert!(!by_name[0].offered);
    assert!(world.found(&world.disk(1), NO_DAT, true)[0].offered);
    let refused = world.add(NO_DAT, false).unwrap_err();
    assert!(refused.contains("no longer the ones offered"), "{refused}");
    assert_eq!(world.copies().len(), 2);
    world.add(&dat, false).unwrap();
    assert_eq!(world.copies().len(), 3);
}

#[test]
fn adding_a_found_disk_backs_up_first_copies_only_it_and_undo_takes_back_exactly_that() {
    let world = World::new();
    let before = listing(std::slice::from_ref(&world.folders.copies)).unwrap();
    let added = world.add(NO_DAT, true).unwrap();
    assert_eq!(added.status, AddedStatus::Added);
    assert_eq!(added.names(), ["Game (Disk 3).d64"]);
    assert_eq!(world.copies().len(), 3);
    // A backup was made first, of the copy as it was.
    assert!(fs::read_dir(&world.folders.snapshots).unwrap().count() > 0);
    // Nothing that was in the copy changed; the original is untouched.
    let played = world.played(&world.disk(1));
    assert_eq!(played.len(), 3);
    assert_eq!(fs::read_to_string(&played[0]).unwrap(), "saved on disk 1");
    assert_eq!(fs::read_to_string(world.disk(3)).unwrap(), "disk 3");
    assert!(world.found(&world.disk(1), NO_DAT, true).is_empty());
    // Undo: exactly what was made goes, the rest stays.
    let to_undo = world.to_undo(&world.disk(1)).unwrap();
    assert_eq!(to_undo.journal, added.journal);
    assert_eq!(
        undo_added_disks(&world.folders, &to_undo, &NoEmulator).unwrap(),
        ["Game (Disk 3).d64"]
    );
    assert_eq!(world.copies(), ["Game (Disk 1).d64", "Game (Disk 2).d64"]);
    assert_eq!(fs::read_to_string(&played[0]).unwrap(), "saved on disk 1");
    let after = listing(std::slice::from_ref(&world.folders.copies)).unwrap();
    assert_eq!(after, before);
    assert!(world.to_undo(&world.disk(1)).is_none());
    assert!(undo_added_disks(&world.folders, &to_undo, &NoEmulator).is_err());
    // Found again, and offered again.
    assert_eq!(world.found(&world.disk(1), NO_DAT, true).len(), 1);
}

#[test]
fn an_added_disk_the_game_saved_onto_is_never_taken_back() {
    let world = World::new();
    let added = world.add(NO_DAT, true).unwrap();
    let copy = &added
        .files
        .iter()
        .find(|f| f.path.extension().is_some_and(|x| x == "d64"))
        .unwrap()
        .path;
    fs::write(copy, "saved on disk 3").unwrap();
    let refused = undo_added_disks(&world.folders, &added, &NoEmulator).unwrap_err();
    assert!(refused.contains("Nothing was removed"), "{refused}");
    assert_eq!(fs::read_to_string(copy).unwrap(), "saved on disk 3");
    assert_eq!(world.copies().len(), 3);
}

#[test]
fn nothing_is_added_or_taken_back_while_the_emulator_runs() {
    let world = World::new();
    let (game, disk) = (world.disk(1), world.disk(3));
    let refused = world
        .add_to(&game, &disk, NO_DAT, true, &EmulatorRuns)
        .unwrap_err();
    assert!(refused.contains("close the emulator"), "{refused}");
    assert_eq!(world.copies().len(), 2);
    let added = world.add(NO_DAT, true).unwrap();
    assert!(undo_added_disks(&world.folders, &added, &EmulatorRuns).is_err());
    assert_eq!(world.copies().len(), 3);
}

#[test]
fn an_add_that_never_finished_is_settled_by_undo_and_blocks_another() {
    let world = World::new();
    let mut added = world.add(NO_DAT, true).unwrap();
    // As if it stopped after copying, before the journal said so.
    added.status = AddedStatus::Started;
    added.files.clear();
    added.made_folders.clear();
    write(&added).unwrap();
    let blocked = world.add(NO_DAT, true).unwrap_err();
    assert!(blocked.contains("did not finish"), "{blocked}");
    undo_added_disks(&world.folders, &added, &NoEmulator).unwrap();
    assert_eq!(world.copies().len(), 2);
    world.add(NO_DAT, true).unwrap();
    assert_eq!(world.copies().len(), 3);
}

/// The demo's case: "Trinity (Side C)" is not named as one game with Sides
/// A and B, so only a DAT can say it is theirs. Added, it is kept like a save
/// disk: after the game's own, in the list it is played from.
#[test]
fn a_disk_whose_name_does_not_group_is_found_only_by_a_dat_and_added_beside_the_game() {
    let world = World::new();
    for side in ["A", "B"] {
        fs::write(world.trinity(side), format!("trinity {side}")).unwrap();
    }
    assert_eq!(world.played(&world.trinity("A")).len(), 2);
    fs::write(world.trinity("C"), "trinity c").unwrap();
    let game = world.trinity("A");
    // By name alone, nothing: not even while disks found by name are offered.
    assert!(world.found(&game, NO_DAT, true).is_empty());
    let (a, c) = (world.trinity("A"), world.trinity("C"));
    let dat = move |path: &Path| {
        if path == a || path == c {
            vec![matched("Trinity (1986)(Infocom)")]
        } else {
            Vec::new()
        }
    };
    let offered = world.found(&game, &dat, false);
    assert_eq!(offered.len(), 1, "{offered:?}");
    assert_eq!(offered[0].disk, world.trinity("C"));
    assert!(offered[0].offered && !offered[0].named_with_game);
    let added = world
        .add_to(&game, &world.trinity("C"), &dat, false, &NoEmulator)
        .unwrap();
    let played = world.played(&game);
    assert_eq!(played.len(), 3);
    assert!(played[2].ends_with("Trinity (Side C).d64"), "{played:?}");
    assert_eq!(fs::read_to_string(&played[2]).unwrap(), "trinity c");
    assert!(world.found(&game, &dat, false).is_empty(), "added once");
    undo_added_disks(&world.folders, &added, &NoEmulator).unwrap();
    assert_eq!(world.played(&game).len(), 2);
    assert_eq!(world.found(&game, &dat, false).len(), 1);
    assert_eq!(fs::read_to_string(world.trinity("C")).unwrap(), "trinity c");
}

/// Codex P1 on #696: an add that copied one disk and then failed on the next
/// takes back what it copied (found as Undo finds an unfinished add), and
/// says so only when it did.
#[test]
fn an_add_that_fails_part_way_takes_back_the_disks_it_had_copied() {
    let world = World::new();
    let other = world.dir.path().join("Other Name.d64");
    fs::write(&other, "other disk").unwrap();
    let (one, also) = (world.disk(1), other.clone());
    let dat = move |path: &Path| {
        if path == one || path == also {
            vec![matched("Game (1986)")]
        } else {
            Vec::new()
        }
    };
    let found = world.found(&world.disk(1), &dat, true);
    assert_eq!(found.len(), 2, "{found:?}");
    // The DAT-only disk's folder is taken by a file: its copy fails, after
    // Disk 3 (named with the game) was copied.
    // The copy's own folder, which holds each disk's folder.
    let home = world.played(&world.disk(1))[0]
        .parent()
        .and_then(Path::parent)
        .unwrap()
        .to_path_buf();
    let digest = game_working_copy::digest_of(&other).unwrap();
    let blocker = home.join(format!("save-{}", &digest[..24]));
    fs::write(&blocker, "in the way").unwrap();
    let refused = add_found_disks_with(
        &world.folders,
        &world.disk(1),
        C64,
        &[world.disk(3), other.clone()],
        &dat,
        true,
        NO_HISTORY,
        &NoEmulator,
    )
    .unwrap_err();
    assert!(refused.contains("The copy is as it was"), "{refused}");
    assert_eq!(world.copies(), ["Game (Disk 1).d64", "Game (Disk 2).d64"]);
    assert!(world.to_undo(&world.disk(1)).is_none(), "settled");
    assert_eq!(fs::read_to_string(&blocker).unwrap(), "in the way");
    // Nothing is left half done: the next add works.
    fs::remove_file(&blocker).unwrap();
    world.add(NO_DAT, true).unwrap();
    assert_eq!(world.copies().len(), 3);
}

/// Codex P2 on #696: an Undo that stopped after removing some of the files
/// can be done again; the files still there are still checked.
#[test]
fn an_undo_that_stopped_part_way_can_be_done_again() {
    let world = World::new();
    let added = world.add(NO_DAT, true).unwrap();
    let disk = added
        .files
        .iter()
        .find(|f| f.path.extension().is_some_and(|x| x == "d64"))
        .unwrap()
        .path
        .clone();
    let others: Vec<PathBuf> = added
        .files
        .iter()
        .map(|f| f.path.clone())
        .filter(|path| *path != disk)
        .collect();
    // As if the first removal happened and then it stopped.
    fs::remove_file(&disk).unwrap();
    // A file still there that changed: refused, nothing removed.
    if let Some(note) = others.first() {
        let was = fs::read(note).unwrap();
        fs::write(note, "changed").unwrap();
        let refused = undo_added_disks(&world.folders, &added, &NoEmulator).unwrap_err();
        assert!(refused.contains("Nothing was removed"), "{refused}");
        assert!(note.exists());
        fs::write(note, was).unwrap();
    }
    let to_undo = world.to_undo(&world.disk(1)).unwrap();
    undo_added_disks(&world.folders, &to_undo, &NoEmulator).unwrap();
    assert!(others.iter().all(|path| !path.exists()), "{others:?}");
    assert_eq!(world.copies(), ["Game (Disk 1).d64", "Game (Disk 2).d64"]);
    assert!(world.to_undo(&world.disk(1)).is_none());
}

/// Codex P1 on #735: every disk Undo takes back stays leased from its check
/// to its removal. A program opening one to write in between (the emulator,
/// starting) breaks the lease: nothing is removed, the journal stays, and
/// the program's write lands on the disk, kept.
#[test]
fn a_disk_opened_by_another_program_while_undo_runs_is_never_removed() {
    use std::io::Write;
    use std::os::unix::fs::MetadataExt;
    let world = World::new();
    let added = world.add(NO_DAT, true).unwrap();
    let disk = added
        .files
        .iter()
        .find(|f| f.path.extension().is_some_and(|x| x == "d64"))
        .unwrap()
        .path
        .clone();
    let inode = fs::metadata(&disk).unwrap().ino();
    let writer = std::cell::RefCell::new(None);
    let between = || {
        let disk = disk.clone();
        *writer.borrow_mut() = Some(std::thread::spawn(move || {
            let mut file = fs::OpenOptions::new().append(true).open(&disk).unwrap();
            file.write_all(b" saved").unwrap();
        }));
        let needle = format!(":{inode} ");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !fs::read_to_string("/proc/locks")
            .unwrap_or_default()
            .lines()
            .any(|line| line.contains("BREAKING") && line.contains(&needle))
        {
            assert!(
                std::time::Instant::now() < deadline,
                "opening the disk to write never broke Undo's lease"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    };
    let refused = undo_added_disks_with(&world.folders, &added, &NoEmulator, &between).unwrap_err();
    writer.take().unwrap().join().unwrap();
    assert!(refused.contains("opened by another program"), "{refused}");
    assert_eq!(fs::read_to_string(&disk).unwrap(), "disk 3 saved");
    assert_eq!(world.copies().len(), 3);
    // Still offered for Undo, which now refuses: the game saved onto it.
    let again = world.to_undo(&world.disk(1)).unwrap();
    assert_eq!(again.journal, added.journal);
    assert!(undo_added_disks(&world.folders, &again, &NoEmulator).is_err());
    assert_eq!(world.copies().len(), 3);
}

/// Codex P2 on #735: an add made from one disk's page is the whole game's:
/// its Undo is offered from every disk's page, and an add that never
/// finished blocks another one started from any of them.
#[test]
fn an_add_made_from_one_disks_page_is_seen_from_every_disk_of_the_game() {
    let world = World::new();
    let added = world.add(NO_DAT, true).unwrap();
    for n in [1, 2, 3] {
        let seen = world.to_undo(&world.disk(n));
        assert_eq!(
            seen.map(|a| a.journal),
            Some(added.journal.clone()),
            "disk {n}"
        );
    }
    let mut added = added;
    added.status = AddedStatus::Started;
    write(&added).unwrap();
    fs::write(world.dir.path().join("Game (Disk 4).d64"), "disk 4").unwrap();
    let blocked = world
        .add_to(
            &world.disk(2),
            &world.dir.path().join("Game (Disk 4).d64"),
            NO_DAT,
            true,
            &NoEmulator,
        )
        .unwrap_err();
    assert!(blocked.contains("did not finish"), "{blocked}");
    // Settled from another disk's page.
    let to_undo = world.to_undo(&world.disk(2)).unwrap();
    undo_added_disks(&world.folders, &to_undo, &NoEmulator).unwrap();
    assert_eq!(world.copies().len(), 2);
}

/// Codex P1 on #736: a disk replaced at its path after Undo checked it is
/// never removed: only the file that was checked (its inode, leased) is.
#[test]
fn a_disk_replaced_after_undo_checked_it_survives_undo() {
    let world = World::new();
    let added = world.add(NO_DAT, true).unwrap();
    let disk = added
        .files
        .iter()
        .find(|f| f.path.extension().is_some_and(|x| x == "d64"))
        .unwrap()
        .path
        .clone();
    let moved = disk.with_extension("moved");
    let between = || {
        fs::rename(&disk, &moved).unwrap();
        fs::write(&disk, "replacement").unwrap();
    };
    let refused = undo_added_disks_with(&world.folders, &added, &NoEmulator, &between).unwrap_err();
    assert!(
        refused.contains("replaced after it was checked"),
        "{refused}"
    );
    assert_eq!(fs::read_to_string(&disk).unwrap(), "replacement");
    assert_eq!(fs::read_to_string(&moved).unwrap(), "disk 3");
    // Still offered, and still refused while the replacement is there.
    let again = world.to_undo(&world.disk(1)).unwrap();
    assert_eq!(again.journal, added.journal);
    assert!(undo_added_disks(&world.folders, &again, &NoEmulator).is_err());
    assert_eq!(fs::read_to_string(&disk).unwrap(), "replacement");
}

/// Codex P2 on #736: adds are ordered by the sequence each journal keeps,
/// never by its random name, and every unfinished one blocks another add.
#[test]
fn of_two_adds_in_one_second_the_later_unfinished_one_still_blocks() {
    let world = World::new();
    let first = world.add(NO_DAT, true).unwrap();
    let four = world.dir.path().join("Game (Disk 4).d64");
    fs::write(&four, "disk 4").unwrap();
    let mut later = world
        .add_to(&world.disk(1), &four, NO_DAT, true, &NoEmulator)
        .unwrap();
    assert!(later.sequence > first.sequence);
    // In the same second, the later one stopped before it finished, and its
    // journal's name sorts first.
    let mut first = first;
    let named = |added: &mut AddedDisks, name: &str| {
        let path = added.journal.with_file_name(name);
        fs::rename(&added.journal, &path).unwrap();
        added.journal = path;
    };
    named(&mut first, "added-zzzzzz.json");
    named(&mut later, "added-aaaaaa.json");
    later.unix_seconds = first.unix_seconds;
    later.status = AddedStatus::Started;
    write(&first).unwrap();
    write(&later).unwrap();
    let five = world.dir.path().join("Game (Disk 5).d64");
    fs::write(&five, "disk 5").unwrap();
    let blocked = world
        .add_to(&world.disk(1), &five, NO_DAT, true, &NoEmulator)
        .unwrap_err();
    assert!(blocked.contains("did not finish"), "{blocked}");
    let to_undo = world.to_undo(&world.disk(1)).unwrap();
    assert_eq!(to_undo.journal, later.journal);
}

/// Codex P1 on #738: a disk an interrupted Undo had already moved into its
/// holding folder is leased on the retry from its check to its removal: a
/// program opening it to write in between keeps it, and its write.
#[test]
fn a_held_disk_opened_by_another_program_while_undo_finishes_is_never_removed() {
    use std::io::Write;
    use std::os::unix::fs::MetadataExt;
    let world = World::new();
    let added = world.add(NO_DAT, true).unwrap();
    let file = added
        .files
        .iter()
        .find(|f| f.path.extension().is_some_and(|x| x == "d64"))
        .unwrap()
        .clone();
    // As if the first Undo moved it into its holding folder and then stopped.
    let folder = added
        .folders
        .iter()
        .find(|f| file.path.starts_with(f))
        .unwrap();
    let hold = holding(&added, folder);
    fs::create_dir(&hold).unwrap();
    let held = held_as(&hold, &file);
    fs::rename(&file.path, &held).unwrap();
    let inode = fs::metadata(&held).unwrap().ino();
    let writer = std::cell::RefCell::new(None);
    let between = || {
        if writer.borrow().is_some() {
            return;
        }
        let held = held.clone();
        *writer.borrow_mut() = Some(std::thread::spawn(move || {
            let mut opened = fs::OpenOptions::new().append(true).open(&held).unwrap();
            opened.write_all(b" saved").unwrap();
        }));
        let needle = format!(":{inode} ");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !fs::read_to_string("/proc/locks")
            .unwrap_or_default()
            .lines()
            .any(|line| line.contains("BREAKING") && line.contains(&needle))
        {
            assert!(
                std::time::Instant::now() < deadline,
                "opening the held disk to write never broke the lease"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    };
    let refused = undo_added_disks_with(&world.folders, &added, &NoEmulator, &between).unwrap_err();
    writer.take().unwrap().join().unwrap();
    assert!(refused.contains("opened by another program"), "{refused}");
    assert_eq!(fs::read_to_string(&held).unwrap(), "disk 3 saved");
    assert_eq!(
        world.to_undo(&world.disk(1)).unwrap().journal,
        added.journal
    );
    // Changed since: the next Undo leaves it too.
    assert!(undo_added_disks(&world.folders, &added, &NoEmulator).is_err());
    assert_eq!(fs::read_to_string(&held).unwrap(), "disk 3 saved");
}

/// The same disk, not opened: the retry removes it and the add is undone.
#[test]
fn a_held_disk_left_by_an_interrupted_undo_is_removed_on_the_retry() {
    let world = World::new();
    let added = world.add(NO_DAT, true).unwrap();
    let file = added
        .files
        .iter()
        .find(|f| f.path.extension().is_some_and(|x| x == "d64"))
        .unwrap()
        .clone();
    let folder = added
        .folders
        .iter()
        .find(|f| file.path.starts_with(f))
        .unwrap();
    let hold = holding(&added, folder);
    fs::create_dir(&hold).unwrap();
    let held = held_as(&hold, &file);
    fs::rename(&file.path, &held).unwrap();
    undo_added_disks(&world.folders, &added, &NoEmulator).unwrap();
    assert!(!held.exists() && !hold.exists());
    assert_eq!(world.copies(), ["Game (Disk 1).d64", "Game (Disk 2).d64"]);
}

/// Codex P2 on #740: an Undo that stopped after moving a held disk aside to
/// remove it (`.removing`), before removing it. The retry finds and removes
/// it; the add is undone only once nothing is left held.
#[test]
fn a_disk_left_being_removed_by_an_interrupted_undo_is_removed_on_the_retry() {
    let world = World::new();
    let added = world.add(NO_DAT, true).unwrap();
    let file = added
        .files
        .iter()
        .find(|f| f.path.extension().is_some_and(|x| x == "d64"))
        .unwrap()
        .clone();
    let folder = added
        .folders
        .iter()
        .find(|f| file.path.starts_with(f))
        .unwrap();
    let hold = holding(&added, folder);
    fs::create_dir(&hold).unwrap();
    let removing = held_as(&hold, &file).with_extension("removing");
    fs::rename(&file.path, &removing).unwrap();
    // Something else left held: the add stays unfinished.
    let stray = hold.join("stray");
    fs::write(&stray, "left").unwrap();
    let refused = undo_added_disks(&world.folders, &added, &NoEmulator).unwrap_err();
    assert!(refused.contains("still holds files"), "{refused}");
    assert!(!removing.exists() && stray.exists());
    assert!(world.to_undo(&world.disk(1)).is_some());
    fs::remove_file(&stray).unwrap();
    let to_undo = world.to_undo(&world.disk(1)).unwrap();
    undo_added_disks(&world.folders, &to_undo, &NoEmulator).unwrap();
    assert!(!hold.exists());
    assert_eq!(world.copies(), ["Game (Disk 1).d64", "Game (Disk 2).d64"]);
    assert!(world.to_undo(&world.disk(1)).is_none());
}
