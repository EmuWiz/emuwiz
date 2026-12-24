use super::*;
use crate::launch::execution::tests::staging_serial;
use crate::launch::game_working_copy::{
    KeptDisk, RowKeptStatus, keep_disk_for_row, kept_status_for_row, play_folder_for_row,
    start_again_for_row,
};
use crate::save_snapshots::kept_copies::{self, Folders};
use crate::save_snapshots::tree_restore::TreeRestoreJournal;
use crate::save_snapshots::tree_restore::safety::DirectorySaveBinding;
use sha2::{Digest, Sha256};
use std::fs;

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

/// The emulator runs, whether or not it has the disk open.
struct EmulatorRuns;
impl QuiescenceProvider for EmulatorRuns {
    fn observe(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
        EmulatorQuiescence::Running
    }
}

/// An emulator the scan has no identity for.
struct CannotTell;
impl QuiescenceProvider for CannotTell {
    fn observe(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
        EmulatorQuiescence::Unknown
    }
}

fn no_history(_: &Path) -> Result<Vec<PathBuf>, String> {
    Ok(Vec::new())
}

struct Game {
    _dir: tempfile::TempDir,
    data: PathBuf,
    root: PathBuf,
    row: PathBuf,
}

fn game(bytes: &[u8]) -> Game {
    let dir = tempfile::tempdir().unwrap();
    let library = dir.path().join("library");
    fs::create_dir(&library).unwrap();
    let row = library.join("Game.adf");
    fs::write(&row, bytes).unwrap();
    let data = dir.path().join("data");
    Game {
        root: data.join("game-working"),
        data,
        row,
        _dir: dir,
    }
}

impl Game {
    fn keep(&self) -> KeptDisk {
        keep_disk_for_row(&self.root, &self.row, &self.row, "Amiberry", &no_history).unwrap()
    }

    /// Plays once and saves `progress` onto the kept disk.
    fn played(&self, progress: &[u8]) -> KeptDisk {
        let kept = self.keep();
        fs::write(&kept.handed, progress).unwrap();
        kept
    }
}

/// Every regular file under `dir` with its bytes.
fn everything(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    fn walk(dir: &Path, found: &mut Vec<(PathBuf, Vec<u8>)>) {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                walk(&entry.path(), found);
            } else if kind.is_file() {
                found.push((entry.path(), fs::read(entry.path()).unwrap()));
            }
        }
    }
    let mut found = Vec::new();
    walk(dir, &mut found);
    found.sort();
    found
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[test]
fn reset_keeps_the_saved_disk_beside_the_kept_copies_and_the_game_starts_from_the_original() {
    let _serial = staging_serial();
    let game = game(&[0x61; 4096]);
    let kept = game.played(b"hours of progress");
    let before = everything(&kept.folder);
    assert!(!before.is_empty());

    let aside = reset(&game.root, &kept.folder, Reason::Reset, &NoEmulator).unwrap();

    // Moved whole, nothing deleted, and never inside the kept copies.
    assert!(!kept.folder.exists());
    assert!(aside.entry.starts_with(game.data.join(EARLIER_FOLDER)));
    assert!(!aside.entry.starts_with(&game.root));
    assert!(
        aside
            .entry
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .ends_with("-reset")
    );
    let moved: Vec<(PathBuf, Vec<u8>)> = everything(&aside.copy)
        .into_iter()
        .map(|(path, bytes)| {
            (
                kept.folder.join(path.strip_prefix(&aside.copy).unwrap()),
                bytes,
            )
        })
        .collect();
    assert_eq!(moved, before);

    // The record says what was moved, exactly.
    let record = &aside.record;
    assert_eq!(record.reason, Reason::Reset);
    assert_eq!(
        record.key,
        kept.folder.file_name().unwrap().to_str().unwrap()
    );
    assert_eq!(record.row.as_deref(), Some(game.row.as_path()));
    assert!(!record.kept_by_player);
    assert!(!record.undo_needed);
    let disk = record
        .files
        .iter()
        .find(|file| file.path == Path::new("Game.adf"))
        .unwrap();
    assert_eq!(disk.size, 17);
    assert_eq!(disk.sha256, sha256(b"hours of progress"));
    assert_eq!(record.files.len(), before.len());
    assert_eq!(
        record.total_bytes,
        before
            .iter()
            .map(|(_, bytes)| bytes.len() as u64)
            .sum::<u64>()
    );

    // The next start is from the original, which was never written.
    let fresh = game.keep();
    assert_eq!(fs::read(&fresh.handed).unwrap(), [0x61; 4096]);
    assert_eq!(fs::read(&game.row).unwrap(), [0x61; 4096]);
    assert_eq!(earlier(&game.root, &record.key), [aside.clone()]);
    assert_eq!(earlier_of_row(&game.root, &game.row), [aside]);
}

#[test]
fn use_this_one_again_brings_back_the_exact_bytes_and_deletes_nothing() {
    let _serial = staging_serial();
    let game = game(&[0x62; 4096]);
    let kept = game.played(b"first playthrough");
    let aside = reset(&game.root, &kept.folder, Reason::Reset, &NoEmulator).unwrap();
    let earlier_before = everything(&aside.entry);
    game.played(b"second playthrough");

    let used = use_again(&game.root, &aside.entry, &NoEmulator).unwrap();

    assert_eq!(used.folder, kept.folder);
    assert_eq!(fs::read(&game.keep().handed).unwrap(), b"first playthrough");
    // The disk that was current is kept too, and needed for Undo.
    let replaced = used.replaced.unwrap();
    assert_eq!(replaced.record.reason, Reason::ReplacedByEarlier);
    assert_eq!(replaced.undo_hold, Some(UndoHold::Live));
    assert_eq!(
        fs::read(replaced.copy.join("Game.adf")).unwrap(),
        b"second playthrough"
    );
    // The earlier copy was read, not moved or rewritten.
    assert_eq!(everything(&aside.entry), earlier_before);
    assert_eq!(earlier(&game.root, &aside.record.key).len(), 2);

    // Undo: the replaced one is used again the same way.
    use_again(&game.root, &replaced.entry, &NoEmulator).unwrap();
    assert_eq!(
        fs::read(&game.keep().handed).unwrap(),
        b"second playthrough"
    );
    assert_eq!(earlier(&game.root, &aside.record.key).len(), 3);
    assert_eq!(fs::read(&game.row).unwrap(), [0x62; 4096]);
}

/// A copy that reports success and is not the recorded disk: one byte is
/// wrong, or the end is missing.
#[test]
fn a_copy_that_did_not_arrive_whole_is_never_used() {
    let _serial = staging_serial();
    let game = game(&[0x64; 4096]);
    let kept = game.played(b"first playthrough");
    let aside = reset(&game.root, &kept.folder, Reason::Reset, &NoEmulator).unwrap();
    game.played(b"second playthrough");
    let before = everything(&game.data);

    for arrived in [&b"first plaything!!"[..], b"first play"] {
        let refused = use_again_copying(&game.root, &aside.entry, &NoEmulator, &|_, to| {
            fs::write(to, arrived)?;
            Ok(arrived.len() as u64)
        })
        .unwrap_err();
        assert!(refused.contains("Nothing was changed"), "{refused}");
        // The current disk is where it was and nothing is left over.
        assert_eq!(everything(&game.data), before);
        assert_eq!(earlier(&game.root, &aside.record.key).len(), 1);
    }
    use_again(&game.root, &aside.entry, &NoEmulator).unwrap();
    assert_eq!(fs::read(&game.keep().handed).unwrap(), b"first playthrough");
}

#[test]
fn nothing_is_moved_while_the_saved_disk_is_open_for_writing() {
    let _serial = staging_serial();
    let game = game(&[0x63; 4096]);
    let kept = game.played(b"progress");
    let before = everything(&game.data);
    // What a running emulator has.
    let open = fs::OpenOptions::new().write(true).open(&kept.disk).unwrap();

    let refused = reset(&game.root, &kept.folder, Reason::Reset, &NoEmulator).unwrap_err();

    assert!(refused.contains("Nothing was changed"), "{refused}");
    assert_eq!(everything(&game.data), before);
    assert!(earlier_of_row(&game.root, &game.row).is_empty());
    drop(open);
    reset(&game.root, &kept.folder, Reason::Reset, &NoEmulator).unwrap();
}

/// The refusal `attempt` gives, with the one transient answer waited out: a
/// program another test starts at that moment holds, between its fork and its
/// exec, a copy of whatever write handle this process had open a moment ago
/// (every handle is close-on-exec, so only that short window exists), and the
/// kept-folder check then says "another program has its saved disk open".
/// Anything else is returned at once; the answer wanted is still required
/// (the callers assert on it), and a handle that never goes away fails after
/// the bound instead of passing.
fn refusal_once_nothing_transient_holds_the_disk<T: std::fmt::Debug>(
    mut attempt: impl FnMut() -> Result<T, String>,
) -> String {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let refused = attempt().expect_err("it must be refused");
        if !refused.contains(IN_USE) || std::time::Instant::now() >= until {
            return refused;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

#[test]
fn reset_and_use_again_are_refused_while_the_emulator_runs_and_work_once_it_has_closed() {
    let _serial = staging_serial();
    let game = game(&[0x69; 4096]);
    let kept = game.played(b"first");
    let aside = reset(&game.root, &kept.folder, Reason::Reset, &NoEmulator).unwrap();
    game.played(b"second");
    let before = everything(&game.data);

    // Running, with no file of the kept folder open: the disk is not inserted.
    let refused = refusal_once_nothing_transient_holds_the_disk(|| {
        reset(&game.root, &kept.folder, Reason::Reset, &EmulatorRuns)
    });
    assert!(refused.contains("emulator is running"), "{refused}");
    assert!(refused.contains("Nothing was changed"), "{refused}");
    let refused = refusal_once_nothing_transient_holds_the_disk(|| {
        use_again(&game.root, &aside.entry, &EmulatorRuns)
    });
    assert!(refused.contains("emulator is running"), "{refused}");
    assert_eq!(everything(&game.data), before);

    // An emulator the scan cannot identify is refused too, never "closed".
    let refused = refusal_once_nothing_transient_holds_the_disk(|| {
        reset(&game.root, &kept.folder, Reason::Reset, &CannotTell)
    });
    assert!(refused.contains("cannot tell"), "{refused}");
    let refused = refusal_once_nothing_transient_holds_the_disk(|| {
        use_again(&game.root, &aside.entry, &CannotTell)
    });
    assert!(refused.contains("cannot tell"), "{refused}");
    assert_eq!(everything(&game.data), before);

    // Closed: both work.
    use_again(&game.root, &aside.entry, &NoEmulator).unwrap();
    assert_eq!(fs::read(&game.keep().handed).unwrap(), b"first");
    reset(&game.root, &kept.folder, Reason::Reset, &NoEmulator).unwrap();
}

#[test]
fn nothing_is_moved_while_a_restore_of_the_kept_folder_is_unfinished() {
    let _serial = staging_serial();
    let game = game(&[0x64; 4096]);
    let kept = game.played(b"progress");
    // A restore's lock beside the folder, and a journal that cannot be read:
    // what `kept_copies::restore_unsettled` treats as unfinished.
    let token: String = Sha256::digest(kept.folder.as_os_str().as_encoded_bytes())
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect();
    fs::write(
        game.root.join(format!(".emuwiz-restore-lock-{token}")),
        b"x",
    )
    .unwrap();
    let journals = game.data.join("kept-copy-restores");
    fs::create_dir(&journals).unwrap();
    fs::write(journals.join("unfinished.json"), b"not a journal").unwrap();
    assert!(crate::save_snapshots::kept_copies::restore_unsettled(
        &kept.folder
    ));
    let before = everything(&game.root);

    let refused = reset(&game.root, &kept.folder, Reason::Reset, &NoEmulator).unwrap_err();

    assert!(refused.contains("has not finished"), "{refused}");
    assert_eq!(everything(&game.root), before);
    assert!(!game.data.join(EARLIER_FOLDER).exists());
}

#[test]
fn the_keep_tick_is_recorded_and_the_copy_is_not_touched() {
    let _serial = staging_serial();
    let game = game(&[0x65; 4096]);
    let kept = game.played(b"progress");
    let aside = reset(&game.root, &kept.folder, Reason::StartAgain, &NoEmulator).unwrap();
    let copy_before = everything(&aside.copy);

    set_kept_by_player(&aside.entry, true).unwrap();
    let listed = earlier(&game.root, &aside.record.key);
    assert!(listed[0].record.kept_by_player);
    assert_eq!(listed[0].record.reason, Reason::StartAgain);
    assert_eq!(listed[0].record.files, aside.record.files);
    assert_eq!(everything(&aside.copy), copy_before);

    set_kept_by_player(&aside.entry, false).unwrap();
    assert!(
        !earlier(&game.root, &aside.record.key)[0]
            .record
            .kept_by_player
    );
}

#[test]
fn an_earlier_disk_that_is_not_what_was_recorded_is_not_used() {
    let _serial = staging_serial();
    let game = game(&[0x66; 4096]);
    let kept = game.played(b"progress");
    let aside = reset(&game.root, &kept.folder, Reason::Reset, &NoEmulator).unwrap();
    let current = game.played(b"newer progress");
    fs::write(aside.copy.join("Game.adf"), b"progresS").unwrap();

    let refused = use_again(&game.root, &aside.entry, &NoEmulator).unwrap_err();

    assert!(refused.contains("Nothing was changed"), "{refused}");
    // The player is told where it is.
    assert!(
        refused.contains(&aside.copy.display().to_string()),
        "{refused}"
    );
    assert_eq!(fs::read(&current.disk).unwrap(), b"newer progress");
    assert_eq!(earlier(&game.root, &aside.record.key).len(), 1);
    // Something that is not an earlier saved disk at all is refused too.
    assert!(use_again(&game.root, &current.folder, &NoEmulator).is_err());
    assert_eq!(fs::read(&current.disk).unwrap(), b"newer progress");
}

#[test]
fn a_folders_files_are_listed_with_their_count_and_total() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("upper");
    fs::create_dir_all(folder.join("SAVES")).unwrap();
    fs::write(folder.join("GAME.CFG"), [0; 10]).unwrap();
    fs::write(folder.join("SAVES/SLOT1.SAV"), [0; 300]).unwrap();

    let listing = files_of(&folder).unwrap();
    assert_eq!(listing.count, 2);
    assert_eq!(listing.total_bytes, 310);
    assert!(!listing.over_backup_bound());
    assert_eq!(
        listing.files,
        [
            ListedFile {
                path: "GAME.CFG".into(),
                size: 10
            },
            ListedFile {
                path: "SAVES/SLOT1.SAV".into(),
                size: 300
            },
        ]
    );

    // A link is not followed and not listed: the folder is refused.
    std::os::unix::fs::symlink("/etc/hostname", folder.join("link")).unwrap();
    assert!(files_of(&folder).is_err());
}

#[test]
fn an_earlier_disk_used_again_is_played_even_after_starting_again_from_a_new_original() {
    let _serial = staging_serial();
    let game = game(&[0x67; 4096]);
    let first = game.played(b"progress on the old original");
    fs::write(&game.row, [0x68; 4096]).unwrap();
    start_again_for_row(&game.root, &game.row, &game.row, &no_history).unwrap();
    // The player later resets the old folder, then wants it back.
    let aside = reset(&game.root, &first.folder, Reason::Reset, &NoEmulator).unwrap();
    let used = use_again(&game.root, &aside.entry, &NoEmulator).unwrap();
    assert!(used.replaced.is_none());
    play_folder_for_row(&game.root, &used.folder, &game.row, &game.row, &no_history).unwrap();

    assert_eq!(
        kept_status_for_row(&game.root, &game.row, &game.row, &no_history),
        RowKeptStatus::Kept {
            folder: first.folder.clone(),
            disk: first.disk.clone(),
        }
    );
    assert_eq!(
        fs::read(&game.keep().handed).unwrap(),
        b"progress on the old original"
    );
}

fn folders(game: &Game) -> Folders {
    Folders {
        copies: game.root.clone(),
        snapshots: game.data.join("snapshots"),
        journals: game.data.join("kept-copy-restores"),
        status: game.data.join("kept-copy-backups"),
        destination: None,
        automatic: true,
        keep: 3,
    }
}

/// VULCAN's Test A: a backup made before a Reset is restored onto the fresh
/// copy. The fresh progress is backed up first, Undo brings it back, and the
/// earlier saved disk is not touched by any of it.
#[test]
fn a_backup_from_before_a_reset_restores_and_undo_brings_fresh_progress_back() {
    let _serial = staging_serial();
    let game = game(&[0x6a; 4096]);
    let folders = folders(&game);
    let kept = game.played(b"progress before the reset");
    let backup = kept_copies::back_up(&folders, &kept.folder, &NoEmulator)
        .unwrap()
        .snapshot;
    let aside = reset(&game.root, &kept.folder, Reason::Reset, &NoEmulator).unwrap();
    let fresh = game.played(b"fresh progress");
    assert_eq!(fresh.folder, kept.folder);
    let earlier_before = everything(&aside.entry);

    let preview = kept_copies::preview(&folders, &backup, &NoEmulator).unwrap();
    assert!(preview.ready(), "{:?}", preview.refusals);
    let journal = kept_copies::restore(&folders, &backup, &preview, &NoEmulator).unwrap();
    assert_eq!(fs::read(&kept.disk).unwrap(), b"progress before the reset");
    // The fresh progress was backed up before it was replaced.
    let found = kept_copies::for_game(&folders, &game.row, &[], &NoEmulator);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].backups.len(), 2);

    kept_copies::undo(&journal, &NoEmulator).unwrap();
    assert_eq!(fs::read(&kept.disk).unwrap(), b"fresh progress");
    assert_eq!(everything(&aside.entry), earlier_before);
    assert_eq!(fs::read(&game.row).unwrap(), [0x6a; 4096]);
}

/// VULCAN's Test B: a restore, then a Reset, then that restore's Undo. The
/// Undo must never be applied over the fresh copy, and the copy the Reset
/// moved aside is held for that Undo.
#[test]
fn an_undo_from_before_a_reset_is_never_applied_over_the_fresh_copy() {
    let _serial = staging_serial();
    let game = game(&[0x6b; 4096]);
    let folders = folders(&game);
    let kept = game.played(b"backed up progress");
    let backup = kept_copies::back_up(&folders, &kept.folder, &NoEmulator)
        .unwrap()
        .snapshot;
    fs::write(&kept.disk, b"later progress").unwrap();
    let preview = kept_copies::preview(&folders, &backup, &NoEmulator).unwrap();
    assert!(preview.ready(), "{:?}", preview.refusals);
    let journal = kept_copies::restore(&folders, &backup, &preview, &NoEmulator).unwrap();
    assert_eq!(fs::read(&kept.disk).unwrap(), b"backed up progress");

    let aside = reset(&game.root, &kept.folder, Reason::Reset, &NoEmulator).unwrap();
    assert_eq!(aside.undo_hold, Some(UndoHold::Live));
    let fresh = game.played(b"fresh progress");
    let earlier_before = everything(&aside.entry);

    let undone = kept_copies::undo(&journal, &NoEmulator);

    assert!(undone.is_err(), "{undone:?}");
    assert_eq!(fs::read(&fresh.disk).unwrap(), b"fresh progress");
    assert_eq!(everything(&aside.entry), earlier_before);
}

#[test]
fn an_earlier_saved_disk_is_removed_only_by_the_player_and_never_a_kept_or_needed_one() {
    let _serial = staging_serial();
    let game = game(&[0x72; 4096]);
    let kept = game.played(b"first");
    let aside = reset(&game.root, &kept.folder, Reason::Reset, &NoEmulator).unwrap();
    let current = game.played(b"second");
    let before = everything(&game.data);

    // The player's Keep mark refuses, with the reason.
    set_kept_by_player(&aside.entry, true).unwrap();
    let refused = remove_earlier(&game.root, &aside.entry, &NoEmulator).unwrap_err();
    assert!(refused.contains("Untick Keep"), "{refused}");
    set_kept_by_player(&aside.entry, false).unwrap();
    // So does a running emulator, and one the scan cannot identify.
    let refused = remove_earlier(&game.root, &aside.entry, &EmulatorRuns).unwrap_err();
    assert!(refused.contains("emulator is running"), "{refused}");
    let refused = remove_earlier(&game.root, &aside.entry, &CannotTell).unwrap_err();
    assert!(refused.contains("cannot tell"), "{refused}");
    // Only a recorded entry exactly where earlier disks are kept: never the
    // current saved disk, never a folder above.
    assert!(remove_earlier(&game.root, &current.folder, &NoEmulator).is_err());
    assert!(remove_earlier(&game.root, aside.entry.parent().unwrap(), &NoEmulator).is_err());
    assert!(remove_earlier(&game.root, &aside.copy, &NoEmulator).is_err());
    assert_eq!(everything(&game.data).len(), before.len());
    assert!(aside.copy.exists());

    // Confirmed by the player, with the emulator closed: gone for good, the
    // freed bytes reported, one journal line, the current disk untouched.
    let removed = remove_earlier(&game.root, &aside.entry, &NoEmulator).unwrap();
    assert_eq!(removed.bytes, aside.record.total_bytes);
    assert!(!aside.entry.exists());
    assert!(earlier(&game.root, &aside.record.key).is_empty());
    let journal = fs::read_to_string(aside.entry.parent().unwrap().join("journal.log")).unwrap();
    assert!(
        journal.contains("removed by the player: earlier saved disk"),
        "{journal}"
    );
    assert!(journal.contains(&aside.record.files[0].sha256), "{journal}");
    assert_eq!(fs::read(&game.keep().handed).unwrap(), b"second");
}

/// Backs the kept disk up, saves `then` over it and restores the backup:
/// the restore's journal.
fn restored(game: &Game, folders: &Folders, kept: &KeptDisk, then: &[u8]) -> TreeRestoreJournal {
    let backup = kept_copies::back_up(folders, &kept.folder, &NoEmulator)
        .unwrap()
        .snapshot;
    fs::write(&kept.disk, then).unwrap();
    let preview = kept_copies::preview(folders, &backup, &NoEmulator).unwrap();
    assert!(preview.ready(), "{:?}", preview.refusals);
    let _ = game;
    kept_copies::restore(folders, &backup, &preview, &NoEmulator).unwrap()
}

/// Moves when an earlier disk was set aside by `seconds` (all of a test runs
/// within one second; the order of events is what is tested).
fn shift_moved(entry: &Path, seconds: i64) {
    let path = entry.join(RECORD_NAME);
    let mut record: EarlierRecord = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    record.moved_unix_seconds = record.moved_unix_seconds.saturating_add_signed(seconds);
    fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
}

fn listed(game: &Game, entry: &Path) -> Earlier {
    earlier_of_row(&game.root, &game.row)
        .into_iter()
        .find(|found| found.entry == entry)
        .unwrap()
}

/// VULCAN rule 2026-12-06: an undone restore holds nothing.
#[test]
fn an_undone_restore_releases_the_disk_it_named() {
    let _serial = staging_serial();
    let game = game(&[0x74; 4096]);
    let folders = folders(&game);
    let kept = game.played(b"saved");
    let journal = restored(&game, &folders, &kept, b"later");
    kept_copies::undo(&journal, &NoEmulator).unwrap();
    assert!(
        crate::save_snapshots::tree_restore::safety::undone_marker_path(&journal.journal_path)
            .is_file()
    );
    assert!(journal.journal_path.is_file(), "the journal itself is kept");
    let aside = reset(&game.root, &kept.folder, Reason::Reset, &NoEmulator).unwrap();

    assert_eq!(aside.undo_hold, None);
    assert_eq!(listed(&game, &aside.entry).undo_hold, None);
    remove_earlier(&game.root, &aside.entry, &NoEmulator).unwrap();
    assert!(!aside.entry.exists());
}

/// A newer "Use this one again" supersedes a restore that was never undone.
#[test]
fn a_superseded_restore_releases_the_disk_it_named() {
    let _serial = staging_serial();
    let game = game(&[0x75; 4096]);
    let folders = folders(&game);
    let kept = game.played(b"saved");
    let _journal = restored(&game, &folders, &kept, b"later");
    let first = reset(&game.root, &kept.folder, Reason::Reset, &NoEmulator).unwrap();
    assert_eq!(first.undo_hold, Some(UndoHold::Live));
    game.played(b"second disk");

    let used = use_again(&game.root, &first.entry, &NoEmulator).unwrap();
    let replaced = used.replaced.unwrap();
    shift_moved(&replaced.entry, 10);

    assert_eq!(listed(&game, &first.entry).undo_hold, None);
    assert_eq!(
        listed(&game, &replaced.entry).undo_hold,
        Some(UndoHold::Live)
    );
    let refused = remove_earlier(&game.root, &replaced.entry, &NoEmulator).unwrap_err();
    assert!(refused.contains("undo a restore"), "{refused}");
    remove_earlier(&game.root, &first.entry, &NoEmulator).unwrap();
    assert!(replaced.copy.exists());
}

/// A live restore holds only the disk it went into, also after later play.
#[test]
fn a_live_restore_holds_only_its_own_disk() {
    let _serial = staging_serial();
    let game = game(&[0x76; 4096]);
    let folders = folders(&game);
    let first = game.played(b"first");
    let other = reset(&game.root, &first.folder, Reason::Reset, &NoEmulator).unwrap();
    shift_moved(&other.entry, -10);
    let kept = game.played(b"second");
    let _journal = restored(&game, &folders, &kept, b"later");
    let named = reset(&game.root, &kept.folder, Reason::Reset, &NoEmulator).unwrap();
    // Later play on a new disk releases nothing.
    game.played(b"played after the restore");

    assert_eq!(listed(&game, &named.entry).undo_hold, Some(UndoHold::Live));
    assert_eq!(listed(&game, &other.entry).undo_hold, None);
    let refused = remove_earlier(&game.root, &named.entry, &NoEmulator).unwrap_err();
    assert!(refused.contains("undo a restore"), "{refused}");
    assert!(named.copy.exists());
    remove_earlier(&game.root, &other.entry, &NoEmulator).unwrap();
}

/// A journal that cannot be read holds every disk, and says why.
#[test]
fn an_unreadable_restore_journal_keeps_holding() {
    let _serial = staging_serial();
    let game = game(&[0x77; 4096]);
    let kept = game.played(b"progress");
    let aside = reset(&game.root, &kept.folder, Reason::Reset, &NoEmulator).unwrap();
    // A stored flag of the old format is no longer what holds a disk.
    let record_path = aside.entry.join(RECORD_NAME);
    let mut record: EarlierRecord =
        serde_json::from_slice(&fs::read(&record_path).unwrap()).unwrap();
    record.undo_needed = true;
    fs::write(&record_path, serde_json::to_vec(&record).unwrap()).unwrap();
    assert_eq!(listed(&game, &aside.entry).undo_hold, None);

    let journals = game.data.join("kept-copy-restores");
    fs::create_dir_all(&journals).unwrap();
    let broken = journals.join("tree-restore-1-1-1.json");
    fs::write(&broken, b"{ not a journal").unwrap();

    assert_eq!(
        listed(&game, &aside.entry).undo_hold,
        Some(UndoHold::Unreadable(broken.clone()))
    );
    let refused = remove_earlier(&game.root, &aside.entry, &NoEmulator).unwrap_err();
    assert!(refused.contains("cannot be read"), "{refused}");
    assert!(aside.copy.exists());
}

/// The Undo is refused, changing nothing, when its marker cannot be written.
#[test]
fn an_undo_whose_marker_cannot_be_written_is_refused() {
    let _serial = staging_serial();
    let game = game(&[0x78; 4096]);
    let folders = folders(&game);
    let kept = game.played(b"saved");
    let journal = restored(&game, &folders, &kept, b"later");
    let marker =
        crate::save_snapshots::tree_restore::safety::undone_marker_path(&journal.journal_path);
    fs::create_dir(&marker).unwrap();

    assert!(kept_copies::undo(&journal, &NoEmulator).is_err());
    assert_eq!(fs::read(&kept.disk).unwrap(), b"saved");
    assert!(marker.is_dir());
}

/// Review R1 of #776: when the removal's journal line cannot be written,
/// nothing is deleted and the earlier disk is put back where it was.
#[test]
fn a_removal_that_cannot_be_written_down_deletes_nothing() {
    let _serial = staging_serial();
    let game = game(&[0x79; 4096]);
    let kept = game.played(b"progress");
    let aside = reset(&game.root, &kept.folder, Reason::Reset, &NoEmulator).unwrap();
    let before = everything(&aside.entry);
    let journal = aside.entry.parent().unwrap().join("journal.log");
    let _ = fs::remove_file(&journal);
    fs::create_dir(&journal).unwrap();

    let refused = remove_earlier(&game.root, &aside.entry, &NoEmulator).unwrap_err();

    assert!(refused.contains("nothing was removed"), "{refused}");
    assert_eq!(everything(&aside.entry), before);
    assert_eq!(listed(&game, &aside.entry).entry, aside.entry);
}

/// Review R2 of #776: the crash state where the Undo marker was written but
/// the journal was never saved as Undoing (still Published) is an Undo that
/// did not happen: the disk stays held.
#[test]
fn a_marker_beside_a_journal_still_published_keeps_holding() {
    let _serial = staging_serial();
    let game = game(&[0x7a; 4096]);
    let folders = folders(&game);
    let kept = game.played(b"saved");
    let journal = restored(&game, &folders, &kept, b"later");
    assert_eq!(
        journal.status,
        crate::save_snapshots::tree_restore::TreeRestoreStatus::Published
    );
    let marker =
        crate::save_snapshots::tree_restore::safety::undone_marker_path(&journal.journal_path);
    fs::write(&marker, journal.transaction_id.as_bytes()).unwrap();
    let aside = reset(&game.root, &kept.folder, Reason::Reset, &NoEmulator).unwrap();

    assert_eq!(listed(&game, &aside.entry).undo_hold, Some(UndoHold::Live));
    let refused = remove_earlier(&game.root, &aside.entry, &NoEmulator).unwrap_err();
    assert!(refused.contains("undo a restore"), "{refused}");
    assert!(aside.copy.exists());
}

/// Review R3 of #776: disks set aside in the same second as the restore
/// cannot be told apart, so each of them is held, not just one.
#[test]
fn every_disk_set_aside_with_the_restore_is_held() {
    let _serial = staging_serial();
    let game = game(&[0x7b; 4096]);
    let folders = folders(&game);
    let kept = game.played(b"saved");
    let journal = restored(&game, &folders, &kept, b"later");
    let started = journal.started_unix_seconds;
    let named = reset(&game.root, &kept.folder, Reason::Reset, &NoEmulator).unwrap();
    let next = game.played(b"next disk");
    let also = reset(&game.root, &next.folder, Reason::Reset, &NoEmulator).unwrap();
    set_moved(&named.entry, started);
    set_moved(&also.entry, started);

    assert_eq!(listed(&game, &named.entry).undo_hold, Some(UndoHold::Live));
    assert_eq!(listed(&game, &also.entry).undo_hold, Some(UndoHold::Live));
    // One set aside strictly after the first later move is not held.
    let last = game.played(b"last disk");
    let later = reset(&game.root, &last.folder, Reason::Reset, &NoEmulator).unwrap();
    set_moved(&also.entry, started + 5);
    set_moved(&later.entry, started + 10);
    assert_eq!(listed(&game, &named.entry).undo_hold, Some(UndoHold::Live));
    assert_eq!(listed(&game, &also.entry).undo_hold, Some(UndoHold::Live));
    assert_eq!(listed(&game, &later.entry).undo_hold, None);
}

/// Review F1 of #776: a journal naming the kept folder through another
/// spelling of the same data folder still holds its disk.
#[cfg(unix)]
#[test]
fn a_journal_naming_the_folder_another_way_keeps_holding() {
    let _serial = staging_serial();
    let game = game(&[0x7c; 4096]);
    let folders = folders(&game);
    let kept = game.played(b"saved");
    let journal = restored(&game, &folders, &kept, b"later");
    let destination = journal.destination_root.clone();
    let data = destination.parent().unwrap().parent().unwrap();
    let alias = data.parent().unwrap().join("data-alias");
    std::os::unix::fs::symlink(data, &alias).unwrap();
    let mut respelt = journal.clone();
    respelt.destination_root = alias.join(destination.strip_prefix(data).unwrap());
    fs::write(&journal.journal_path, serde_json::to_vec(&respelt).unwrap()).unwrap();
    let aside = reset(&game.root, &kept.folder, Reason::Reset, &NoEmulator).unwrap();

    assert_eq!(listed(&game, &aside.entry).undo_hold, Some(UndoHold::Live));
}

fn set_moved(entry: &Path, unix_seconds: u64) {
    let path = entry.join(RECORD_NAME);
    let mut record: EarlierRecord = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    record.moved_unix_seconds = unix_seconds;
    fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
}

type Happens = Box<dyn FnOnce(&Path)>;

thread_local! {
    static SECOND_LOOK: std::cell::RefCell<Option<Happens>> =
        const { std::cell::RefCell::new(None) };
}

/// Called by `move_aside` just before it lists the files again.
pub(super) fn before_second_look(folder: &Path) {
    if let Some(happens) = SECOND_LOOK.with(|slot| slot.borrow_mut().take()) {
        happens(folder);
    }
}

/// The lease is on the old file: another program could be writing the new one,
/// and what was recorded about the old one would not describe it.
#[test]
fn a_file_replaced_by_one_of_the_same_size_stops_the_move() {
    let _serial = staging_serial();
    let game = game(&[0x73; 4096]);
    let kept = game.played(b"first");
    let disk = kept.disk.clone();
    SECOND_LOOK.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move |folder: &Path| {
            let new = folder.with_file_name("new.tmp");
            fs::write(&new, b"other").unwrap();
            fs::rename(&new, &disk).unwrap();
        }));
    });

    let refused = reset(&game.root, &kept.folder, Reason::Reset, &NoEmulator).unwrap_err();

    assert!(refused.contains("changed while"), "{refused}");
    assert_eq!(fs::read(&kept.disk).unwrap(), b"other");
    let key = kept.folder.file_name().unwrap().to_str().unwrap();
    assert!(earlier(&game.root, key).is_empty());
    let aside = reset(&game.root, &kept.folder, Reason::Reset, &NoEmulator).unwrap();
    // What is recorded now describes the file that was moved.
    let new = sha256(b"other");
    assert!(aside.record.files.iter().any(|file| file.sha256 == new));
}

#[test]
fn a_file_added_while_waiting_stops_the_move_and_nothing_is_changed() {
    let _serial = staging_serial();
    let game = game(&[0x72; 4096]);
    let kept = game.played(b"first");
    SECOND_LOOK.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(|folder: &Path| {
            fs::write(folder.join("added.sav"), b"late").unwrap();
        }));
    });

    let refused = reset(&game.root, &kept.folder, Reason::Reset, &NoEmulator).unwrap_err();

    assert!(refused.contains("changed while"), "{refused}");
    assert_eq!(fs::read(&kept.disk).unwrap(), b"first");
    assert_eq!(fs::read(kept.folder.join("added.sav")).unwrap(), b"late");
    let key = kept.folder.file_name().unwrap().to_str().unwrap();
    assert!(earlier(&game.root, key).is_empty());
    // The next try moves both, and records both.
    let aside = reset(&game.root, &kept.folder, Reason::Reset, &NoEmulator).unwrap();
    assert!(
        aside
            .record
            .files
            .iter()
            .any(|file| file.path == Path::new("added.sav"))
    );
}

/// A game that is just being started has neither a process nor an open file
/// yet; its disk is not moved all the same.
#[test]
fn nothing_is_moved_while_a_game_of_ours_is_being_started() {
    let _serial = staging_serial();
    let game = game(&[0x75; 4096]);
    let kept = game.played(b"first playthrough");
    let aside = reset(&game.root, &kept.folder, Reason::Reset, &NoEmulator).unwrap();
    let current = game.played(b"second playthrough");
    let before = everything(&game.data);

    let starting = Turn::start(&game.root).unwrap();
    let refused = reset(&game.root, &current.folder, Reason::Reset, &NoEmulator).unwrap_err();
    assert!(refused.contains("being started"), "{refused}");
    let refused = use_again(&game.root, &aside.entry, &NoEmulator).unwrap_err();
    assert!(refused.contains("being started"), "{refused}");
    assert_eq!(everything(&game.data), before);

    drop(starting);
    use_again(&game.root, &aside.entry, &NoEmulator).unwrap();
}

/// The moment itself: a start asked for just before the disk is moved, or
/// while the earlier one is being copied back, is refused.
#[test]
fn no_game_starts_in_the_middle_of_a_move() {
    let _serial = staging_serial();
    let game = game(&[0x76; 4096]);
    let kept = game.played(b"first playthrough");
    let asked = std::rc::Rc::new(std::cell::Cell::new(0));
    let (root, seen) = (game.root.clone(), asked.clone());
    SECOND_LOOK.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move |_: &Path| {
            assert!(Turn::start(&root).is_err());
            seen.set(seen.get() + 1);
        }));
    });
    let aside = reset(&game.root, &kept.folder, Reason::Reset, &NoEmulator).unwrap();
    assert_eq!(asked.get(), 1);
    assert!(Turn::start(&game.root).is_ok());

    game.played(b"second playthrough");
    use_again_copying(&game.root, &aside.entry, &NoEmulator, &|from, to| {
        assert!(Turn::start(&game.root).is_err());
        asked.set(asked.get() + 1);
        fs::copy(from, to)
    })
    .unwrap();
    assert!(asked.get() > 1);
    assert!(Turn::start(&game.root).is_ok());
}
