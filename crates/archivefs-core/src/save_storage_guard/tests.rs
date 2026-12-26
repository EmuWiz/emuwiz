//! These run on whatever drive the test's temporary folder is really on:
//! on GitLab's runners that is overlayfs (no trusted lease), on Fox and a
//! workstation ext4 or tmpfs (a trusted lease). Each test says which case it
//! covers, and the storage-dependent ones check both outcomes honestly
//! instead of assuming one.
use super::*;
use crate::save_snapshots::tree_restore::safety::{DirectorySaveBinding, EmulatorQuiescence};

/// A process scan with a fixed answer, for every kind of observation.
struct Scan(EmulatorQuiescence);

impl QuiescenceProvider for Scan {
    fn observe(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
        self.0
    }
    fn observe_missing_target(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
        self.0
    }
}

/// A folder on a drive whose lease EmuWiz trusts: tmpfs at /dev/shm where
/// the system has it, else the ordinary temporary folder when that is
/// trusted. `None` when neither is (then the local-copy success tests have
/// nowhere honest to write, and say so).
fn local_folder_for_tests() -> Option<tempfile::TempDir> {
    let temp = std::env::temp_dir();
    for base in [Path::new("/dev/shm"), temp.as_path()] {
        if let Ok(dir) = tempfile::tempdir_in(base)
            && filesystem_magic(dir.path()).is_some()
            && !card_storage_unprotectable(dir.path())
        {
            return Some(dir);
        }
    }
    None
}

fn original_in(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, bytes).unwrap();
    path
}

fn listing(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn the_sentence_explains_and_never_says_close_the_emulator() {
    for text in [CANNOT_CHANGE_HERE.to_string(), refused_here()] {
        let lower = text.to_lowercase();
        assert!(!lower.contains("close"), "{text}");
        assert!(
            !lower.contains("fuse") && !lower.contains("overlay"),
            "{text}"
        );
        assert!(text.contains("Copy the save to a drive in this computer first"));
        assert!(text.contains("make the change in the emulator itself"));
    }
    assert!(!CANNOT_CHANGE_HERE.contains("Nothing was changed"));
    assert!(refused_here().starts_with("Nothing was changed. EmuWiz can't change saves"));
    let reason = UnwatchableSave {
        filesystem: "NFS".into(),
        cannot_copy: None,
    };
    assert_eq!(reason.sentence(), CANNOT_CHANGE_HERE);
    assert!(reason.advanced().starts_with("Filesystem: NFS."));
}

#[test]
fn a_save_on_trusted_storage_is_never_reported_whatever_the_scan_says() {
    let Some(local) = local_folder_for_tests() else {
        eprintln!("NOT RUN: no lease-trusted folder on this runner");
        return;
    };
    let save = original_in(local.path(), "Game.srm", b"battery");
    for state in [
        EmulatorQuiescence::Unknown,
        EmulatorQuiescence::Closed,
        EmulatorQuiescence::Running,
    ] {
        assert_eq!(
            unwatchable_save(StateEmulator::RetroArch, &save, &Scan(state)),
            None
        );
    }
    assert!(!on_unwatchable_storage(&save));
}

#[test]
fn on_the_runners_own_drive_the_answer_follows_the_storage_and_the_scan() {
    let dir = tempfile::tempdir().unwrap();
    let save = original_in(dir.path(), "Game.srm", b"battery");
    let missing = dir.path().join("New.srm");
    let unknown = unwatchable_save(
        StateEmulator::RetroArch,
        &save,
        &Scan(EmulatorQuiescence::Unknown),
    );
    if on_unwatchable_storage(&save) {
        // GitLab (overlayfs): no lease, so the writer would refuse.
        let reason = unknown.expect("an untrusted drive with an incomplete scan is reported");
        assert_ne!(reason.filesystem, "not known");
        // A save that does not exist yet is judged by its folder.
        assert!(
            unwatchable_save(
                StateEmulator::RetroArch,
                &missing,
                &Scan(EmulatorQuiescence::Unknown)
            )
            .is_some()
        );
        // A complete scan (root, a container) works today: no new refusal.
        assert_eq!(
            unwatchable_save(
                StateEmulator::RetroArch,
                &save,
                &Scan(EmulatorQuiescence::Closed)
            ),
            None
        );
        // Running or in use is a different reason, said by the writer.
        assert_eq!(
            unwatchable_save(
                StateEmulator::RetroArch,
                &save,
                &Scan(EmulatorQuiescence::Running)
            ),
            None
        );
        // An emulator whose closure is never checkable is not this reason.
        assert_eq!(
            unwatchable_save(
                StateEmulator::Dolphin,
                &save,
                &Scan(EmulatorQuiescence::Unknown)
            ),
            None
        );
    } else {
        // Fox or a workstation (ext4, tmpfs): a trusted drive is never this.
        assert_eq!(unknown, None);
    }
}

#[test]
fn a_copy_is_checked_named_like_the_original_and_says_the_game_still_uses_the_original() {
    let source = tempfile::tempdir().unwrap();
    let Some(local) = local_folder_for_tests() else {
        eprintln!("NOT RUN: no lease-trusted folder on this runner");
        return;
    };
    let original = original_in(source.path(), "Game (USA).srm", b"progress 42");
    let before = fs::metadata(&original).unwrap();
    let copy = copy_save_to_this_computer(&original, local.path()).unwrap();
    assert_eq!(copy.path, local.path().join("Game (USA).srm"));
    assert_eq!(fs::read(&copy.path).unwrap(), b"progress 42");
    assert_eq!(copy.bytes, 11);
    assert_eq!(copy.sha256, hex(&Sha256::digest(b"progress 42")));
    let said = copy.summary(&original);
    assert!(said.contains(&copy.path.display().to_string()));
    assert!(said.contains(&original.display().to_string()));
    assert!(said.contains("copy the working copy over the original"));
    assert!(said.contains("never copies changes back"));
    // The original was only read.
    let after = fs::metadata(&original).unwrap();
    assert_eq!(fs::read(&original).unwrap(), b"progress 42");
    assert_eq!(
        (before.ino(), before.mtime(), before.mtime_nsec()),
        (after.ino(), after.mtime(), after.mtime_nsec())
    );
    // Nothing but the copy was left in the folder.
    assert_eq!(listing(local.path()), ["Game (USA).srm"]);
}

#[test]
fn an_existing_file_is_never_overwritten() {
    let source = tempfile::tempdir().unwrap();
    let Some(local) = local_folder_for_tests() else {
        eprintln!("NOT RUN: no lease-trusted folder on this runner");
        return;
    };
    let original = original_in(source.path(), "Game.srm", b"new");
    fs::write(local.path().join("Game.srm"), b"someone else's").unwrap();
    let copy = copy_save_to_this_computer(&original, local.path()).unwrap();
    assert_eq!(copy.path, local.path().join("Game (copy 2).srm"));
    assert_eq!(
        fs::read(local.path().join("Game.srm")).unwrap(),
        b"someone else's"
    );
    assert_eq!(listing(local.path()), ["Game (copy 2).srm", "Game.srm"]);
}

#[test]
fn an_original_that_changes_during_the_copy_leaves_nothing_called_a_copy() {
    let source = tempfile::tempdir().unwrap();
    let Some(local) = local_folder_for_tests() else {
        eprintln!("NOT RUN: no lease-trusted folder on this runner");
        return;
    };
    let original = original_in(source.path(), "Game.srm", b"before");
    let target = original.clone();
    BETWEEN_READS.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || fs::write(&target, b"changed").unwrap()));
    });
    let result = copy_save_to_this_computer(&original, local.path());
    BETWEEN_READS.with(|hook| *hook.borrow_mut() = None);
    assert_eq!(result, Err(CopyStopped::OriginalChanged));
    assert!(
        listing(local.path()).is_empty(),
        "{:?}",
        listing(local.path())
    );
    assert!(
        result
            .unwrap_err()
            .to_string()
            .starts_with("No copy was made")
    );
}

#[test]
fn only_a_single_regular_file_within_the_limit_is_copied() {
    let source = tempfile::tempdir().unwrap();
    let Some(local) = local_folder_for_tests() else {
        eprintln!("NOT RUN: no lease-trusted folder on this runner");
        return;
    };
    let folder_save = source.path().join("SAVEDATA");
    fs::create_dir(&folder_save).unwrap();
    assert_eq!(
        copy_save_to_this_computer(&folder_save, local.path()),
        Err(CopyStopped::NotASingleFile)
    );
    let real = original_in(source.path(), "real.srm", b"x");
    let link = source.path().join("link.srm");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert_eq!(
        copy_save_to_this_computer(&link, local.path()),
        Err(CopyStopped::NotASingleFile)
    );
    let huge = source.path().join("disc.iso");
    fs::File::create(&huge)
        .unwrap()
        .set_len(MAX_COPY_BYTES + 1)
        .unwrap();
    assert_eq!(
        copy_save_to_this_computer(&huge, local.path()),
        Err(CopyStopped::TooLarge {
            bytes: MAX_COPY_BYTES + 1
        })
    );
    assert!(listing(local.path()).is_empty());
}

#[test]
fn the_destination_must_be_a_real_local_folder() {
    let source = tempfile::tempdir().unwrap();
    let original = original_in(source.path(), "Game.srm", b"x");
    // A link to a folder is refused whatever it points at.
    let Some(local) = local_folder_for_tests() else {
        eprintln!("NOT RUN: no lease-trusted folder on this runner");
        return;
    };
    let link = source.path().join("to-local");
    std::os::unix::fs::symlink(local.path(), &link).unwrap();
    assert_eq!(
        copy_save_to_this_computer(&original, &link),
        Err(CopyStopped::DestinationNotLocal)
    );
    assert_eq!(
        copy_save_to_this_computer(&original, &source.path().join("absent")),
        Err(CopyStopped::DestinationNotLocal)
    );
    // On a runner whose own drive is untrusted (GitLab), a folder there is
    // refused as a destination; on a trusted drive it is accepted.
    let elsewhere = tempfile::tempdir().unwrap();
    let result = copy_save_to_this_computer(&original, elsewhere.path());
    if card_storage_unprotectable(elsewhere.path()) {
        assert_eq!(result, Err(CopyStopped::DestinationNotLocal));
        assert!(listing(elsewhere.path()).is_empty());
    } else {
        assert!(result.is_ok(), "{result:?}");
    }
    assert!(listing(local.path()).is_empty());
}

#[test]
fn working_copies_are_remembered_per_original_and_only_while_the_copy_exists() {
    let dir = tempfile::tempdir().unwrap();
    let root = working_copy_root_beside(&dir.path().join("snapshots"));
    assert_eq!(root, dir.path().join("save-working-copies"));
    let copy_a = original_in(dir.path(), "a.srm", b"a");
    let copy_b = original_in(dir.path(), "b.srm", b"b");
    let local = |path: &Path| LocalCopy {
        path: path.to_path_buf(),
        sha256: "00".repeat(32),
        bytes: 1,
    };
    let original = Path::new("/net/saves/Game.srm");
    let first = record_working_copy(&root, original, &local(&copy_a)).unwrap();
    record_working_copy(&root, Path::new("/net/saves/Other.srm"), &local(&copy_b)).unwrap();
    // Recording the same copy again never replaces the first record.
    record_working_copy(&root, original, &local(&copy_a)).unwrap();
    let copies = working_copies_of(&root, original);
    assert_eq!(copies.len(), 1, "{copies:?}");
    assert_eq!(copies[0].copy, copy_a);
    assert_eq!(
        working_copy_at(&root, &copy_b).unwrap().original,
        Path::new("/net/saves/Other.srm")
    );
    let said = first.explanation();
    assert!(said.contains(&copy_a.display().to_string()));
    assert!(said.contains("/net/saves/Game.srm"));
    assert!(said.contains("the game still uses the original save"));
    assert!(said.contains("close the emulator on every device that uses this save"));
    assert!(said.contains("never copies changes back"));
    // A copy the person deleted is no longer offered.
    fs::remove_file(&copy_a).unwrap();
    assert!(working_copies_of(&root, original).is_empty());
    assert!(working_copy_at(&root, &copy_a).is_none());
    // A record file that is not EmuWiz's JSON is skipped, never fatal.
    fs::write(root.join("junk.json"), b"not json").unwrap();
    assert_eq!(working_copies(&root).len(), 1);
}

#[test]
fn the_reason_a_save_cannot_be_copied_is_the_real_one() {
    let dir = tempfile::tempdir().unwrap();
    let file = original_in(dir.path(), "Game.srm", b"x");
    let folder = dir.path().join("SAVEDATA");
    fs::create_dir(&folder).unwrap();
    let link = dir.path().join("link.srm");
    std::os::unix::fs::symlink(&file, &link).unwrap();
    let huge = dir.path().join("disc.img");
    fs::File::create(&huge)
        .unwrap()
        .set_len(MAX_COPY_BYTES + 1)
        .unwrap();
    assert_eq!(why_not_copyable(&file), None);
    assert_eq!(why_not_copyable(&folder), Some(CANNOT_COPY_YET));
    assert_eq!(why_not_copyable(&huge), Some(CANNOT_COPY_YET));
    assert_eq!(why_not_copyable(&link), Some(CANNOT_COPY_THIS));
    assert_eq!(
        why_not_copyable(&dir.path().join("missing.srm")),
        Some(NOTHING_TO_COPY)
    );
    // A save that cannot be copied is not told to copy it first.
    let cannot = UnwatchableSave {
        filesystem: "NFS".into(),
        cannot_copy: Some(CANNOT_COPY_YET),
    };
    assert!(!cannot.sentence().contains("Copy the save"));
    assert!(
        cannot
            .sentence()
            .contains("Make the change in the emulator itself")
    );
    let can = UnwatchableSave {
        cannot_copy: None,
        ..cannot
    };
    assert_eq!(can.sentence(), CANNOT_CHANGE_HERE);
}

#[test]
fn a_reused_copy_path_belongs_only_to_the_save_copied_there_last() {
    // Review 2026-12-22: the newest record per copy path counts, before the
    // original is looked at, so game A never shows game B's copy.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("save-working-copies");
    let path = original_in(dir.path(), "copy.srm", b"x");
    let local = LocalCopy {
        path: path.clone(),
        sha256: String::new(),
        bytes: 1,
    };
    record_working_copy(&root, Path::new("/net/A.srm"), &local).unwrap();
    record_working_copy(&root, Path::new("/net/B.srm"), &local).unwrap();
    assert!(working_copies_of(&root, Path::new("/net/A.srm")).is_empty());
    assert_eq!(
        working_copies_of(&root, Path::new("/net/B.srm"))[0].copy,
        path
    );
    assert_eq!(
        working_copy_at(&root, &path).unwrap().original,
        Path::new("/net/B.srm")
    );
    assert_eq!(working_copies(&root).len(), 1);
}

#[test]
fn a_refusal_for_a_save_emuwiz_cannot_copy_does_not_say_to_copy_it() {
    let dir = tempfile::tempdir().unwrap();
    let file = original_in(dir.path(), "Game.srm", b"x");
    let folder = dir.path().join("kept-disks");
    fs::create_dir(&folder).unwrap();
    if on_unwatchable_storage(&file) {
        // GitLab (overlayfs): the drive is the reason.
        assert_eq!(
            closure_unknown_words(&file, "other"),
            format!("{} {COPY_FROM_SAVES_PAGE}", refused_here())
        );
        let said = closure_unknown_words(&folder, "other");
        assert!(said.starts_with("Nothing was changed."), "{said}");
        assert!(!said.contains("Copy the save"), "{said}");
        assert!(!said.contains(COPY_FROM_SAVES_PAGE), "{said}");
        // The Save Editor names no button that may not exist for its save.
        assert_eq!(
            closure_unknown_words_naming_no_button(&file, "other"),
            refused_here()
        );
    } else {
        // A trusted drive: the writer's own words.
        assert_eq!(closure_unknown_words(&file, "other"), "other");
        assert_eq!(closure_unknown_words(&folder, "other"), "other");
    }
}

#[test]
fn every_copy_result_says_what_two_matching_reads_do_not_prove() {
    let copy = LocalCopy {
        path: PathBuf::from("/here/Game.srm"),
        sha256: String::new(),
        bytes: 1,
    };
    let original = Path::new("/drive/Game.srm");
    for said in [copy.summary(original), copy.untied_summary(original)] {
        assert!(said.contains(COPY_WHILE_UNSURE), "{said}");
    }
    let untied = copy.untied_summary(original);
    assert!(!untied.contains("still uses the original"), "{untied}");
    assert!(
        untied.contains("The original file at /drive/Game.srm was not changed"),
        "{untied}"
    );
}
