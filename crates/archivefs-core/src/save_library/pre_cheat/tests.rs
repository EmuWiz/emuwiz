use super::*;
use crate::memory_card_inventory::restore_guard::ProcScanQuiescence;
use crate::save_library::storage::Mounts;
use crate::save_snapshots::{
    SaveArtifactType, SaveProvenance, SaveRestoreRefusal, StateCompatibility, create_snapshot,
    list_single_file_restore_receipts,
};
use std::fs;
use std::path::PathBuf;

const GAME: &str = "LooseRomSha256:abc";

struct World {
    dir: tempfile::TempDir,
    save: PathBuf,
    root: PathBuf,
}

fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(dir.path()).unwrap();
    let save = base.join("saves/game.srm");
    fs::create_dir_all(save.parent().unwrap()).unwrap();
    fs::write(&save, b"before cheats").unwrap();
    let root = base.join("snapshots");
    World { dir, save, root }
}

fn location(path: &Path, kind: SaveArtifactType) -> SaveLocation {
    SaveLocation {
        path: path.to_path_buf(),
        emulator: Some("RetroArch".into()),
        profile: Some("profile".into()),
        artifact_type: kind,
        provenance: SaveProvenance::EmulatorProfile,
    }
}

fn sram(w: &World) -> SaveLocation {
    location(&w.save, SaveArtifactType::Sram)
}

/// A fake process table; `processes` are (pid, comm, cmdline).
fn processes(w: &World, name: &str, processes: &[(&str, &str, &[u8])]) -> ProcScanQuiescence {
    let root = w.dir.path().join(name);
    fs::create_dir_all(&root).unwrap();
    for (pid, comm, cmdline) in processes {
        let base = root.join(pid);
        fs::create_dir_all(base.join("fd")).unwrap();
        fs::write(base.join("comm"), format!("{comm}\n")).unwrap();
        fs::write(base.join("cmdline"), cmdline).unwrap();
        fs::write(base.join("status"), "State:\tS (sleeping)\n").unwrap();
    }
    ProcScanQuiescence::with_root(root)
}

fn closed(w: &World) -> ProcScanQuiescence {
    processes(w, "closed", &[("10", "bash", b"/bin/bash\0")])
}

fn protect_now(
    w: &World,
    at: &SaveLocation,
    observer: &dyn QuiescenceProvider,
) -> Result<Protection, String> {
    protect(
        StateEmulator::RetroArch,
        at,
        GAME,
        Some("Game Boy".into()),
        &w.root,
        &Guard::default(),
        observer,
    )
}

fn snapshots(w: &World) -> usize {
    list_snapshots(&w.root).snapshots.len()
}

#[test]
fn a_save_is_kept_verified_once_and_again_only_when_it_changed() {
    let w = world();
    let observer = closed(&w);
    let first = protect_now(&w, &sram(&w), &observer).unwrap();
    let Protection::Made(made) = &first else {
        panic!("{first:?}")
    };
    assert!(is_pre_cheat(made));
    crate::save_snapshots::verify_snapshot(made).unwrap();
    // Unchanged: the same snapshot, nothing new on disk.
    let again = protect_now(&w, &sram(&w), &observer).unwrap();
    assert_eq!(again, Protection::Reused(made.clone()));
    assert_eq!(snapshots(&w), 1);
    // Played on: a new one.
    fs::write(&w.save, b"after some play").unwrap();
    let changed = protect_now(&w, &sram(&w), &observer).unwrap();
    assert!(matches!(&changed, Protection::Made(new) if new != made && is_pre_cheat(new)));
    assert_eq!(snapshots(&w), 2);
    // Nothing is ever put back by protecting.
    assert_eq!(fs::read(&w.save).unwrap(), b"after some play");
}

#[test]
fn only_pre_cheat_snapshots_count_and_an_ordinary_one_is_not_reused() {
    let w = world();
    let ordinary = create_snapshot(&SaveSnapshotRequest {
        location: sram(&w),
        game_identity: Some(GAME.into()),
        platform: None,
        storage_root: w.root.clone(),
        available_space_bytes: None,
        snapshot_id: Some("manual".into()),
        now_unix_seconds: Some(1),
        emulator_use: EmulatorUseStatus::NotDetected,
    })
    .unwrap();
    assert!(!is_pre_cheat(&ordinary));
    assert!(newest(&w.root, &sram(&w), GAME).is_none());
    let made = protect_now(&w, &sram(&w), &closed(&w)).unwrap();
    assert!(matches!(made, Protection::Made(_)));
    let newest = newest(&w.root, &sram(&w), GAME).unwrap();
    assert!(is_pre_cheat(&newest.snapshot));
    // Another game's identity never sees it.
    assert!(super::newest(&w.root, &sram(&w), "LooseRomSha256:other").is_none());
}

#[test]
fn no_save_yet_is_nothing_to_protect_and_nothing_is_made() {
    let w = world();
    fs::remove_file(&w.save).unwrap();
    assert_eq!(
        protect_now(&w, &sram(&w), &closed(&w)).unwrap(),
        Protection::NothingToProtect
    );
    assert!(!w.root.exists());
}

#[test]
fn a_running_retroarch_with_its_own_config_is_seen_and_nothing_is_made() {
    let w = world();
    let observer = processes(
        &w,
        "running",
        &[(
            "11",
            "retroarch",
            b"/usr/bin/retroarch\0--config\0/elsewhere/session/scratch/config/retroarch.cfg\0-L\0core.so\0game.gb\0",
        )],
    );
    let refused = protect_now(&w, &sram(&w), &observer).unwrap_err();
    assert!(refused.contains("running"), "{refused}");
    assert_eq!(snapshots(&w), 0);
    assert_eq!(fs::read(&w.save).unwrap(), b"before cheats");
}

#[test]
fn an_unchanged_save_is_not_reused_while_retroarch_still_runs() {
    let w = world();
    let made = protect_now(&w, &sram(&w), &closed(&w)).unwrap();
    assert!(matches!(made, Protection::Made(_)));
    // RetroArch started elsewhere: the backup still matches, but it is not
    // offered as protection while the save can still be written.
    let running = processes(
        &w,
        "running-again",
        &[("13", "retroarch", b"/usr/bin/retroarch\0")],
    );
    let refused = protect_now(&w, &sram(&w), &running).unwrap_err();
    assert!(refused.contains("running"), "{refused}");
    assert_eq!(snapshots(&w), 1);
    // Closed again: reused, not copied.
    assert!(matches!(
        protect_now(&w, &sram(&w), &closed(&w)).unwrap(),
        Protection::Reused(_)
    ));
    assert_eq!(snapshots(&w), 1);
}

#[test]
fn a_save_on_remote_storage_is_refused_before_it_is_read() {
    let w = world();
    let line = |id: u64, point: &Path, kind: &str, source: &str| {
        let point = point.to_str().unwrap().replace(' ', "\\040");
        format!("{id} 1 0:{id} / {point} rw,relatime shared:1 - {kind} {source} rw\n")
    };
    let mut table = line(1, Path::new("/"), "ext4", "/dev/a");
    table += &line(2, w.save.parent().unwrap(), "fuse", "FuseMount");
    let guard = Guard {
        fixed: Some(Mounts::parse(table.as_bytes())),
    };
    let refused = protect(
        StateEmulator::RetroArch,
        &sram(&w),
        GAME,
        None,
        &w.root,
        &guard,
        &closed(&w),
    )
    .unwrap_err();
    assert!(!refused.is_empty());
    assert!(!w.root.exists());
}

#[test]
fn restore_pre_cheat_save_puts_it_back_and_undo_returns_the_later_one() {
    let w = world();
    let observer = closed(&w);
    protect_now(&w, &sram(&w), &observer).unwrap();
    fs::write(&w.save, b"cheated progress").unwrap();
    let entry = newest(&w.root, &sram(&w), GAME).unwrap();
    assert_eq!(
        restore_refusal(&entry, StateEmulator::RetroArch, &observer, None),
        None
    );
    let confirmed = preview(&entry, StateEmulator::RetroArch, &observer, None);
    let options = SaveRestoreApplyOptions {
        backup_root: w.dir.path().join("restore-backups"),
        receipt_root: w.dir.path().join("restore-receipts"),
        now_unix_seconds: 500,
    };
    let done = restore(
        &entry,
        &confirmed,
        StateEmulator::RetroArch,
        &observer,
        None,
        &options,
    )
    .unwrap();
    assert!(!done.opened_during_restore);
    assert_eq!(fs::read(&w.save).unwrap(), b"before cheats");
    let receipts = list_single_file_restore_receipts(&options.receipt_root, &options.backup_root);
    assert_eq!(receipts.len(), 1);
    undo(&receipts[0], StateEmulator::RetroArch, &observer).unwrap();
    assert_eq!(fs::read(&w.save).unwrap(), b"cheated progress");
}

#[test]
fn a_restore_is_refused_with_a_reason_while_retroarch_runs() {
    let w = world();
    protect_now(&w, &sram(&w), &closed(&w)).unwrap();
    fs::write(&w.save, b"cheated progress").unwrap();
    let entry = newest(&w.root, &sram(&w), GAME).unwrap();
    let running = processes(
        &w,
        "running",
        &[("12", "retroarch", b"/usr/bin/retroarch\0")],
    );
    let why = restore_refusal(&entry, StateEmulator::RetroArch, &running, None).unwrap();
    assert_eq!(why, SaveRestoreRefusal::EmulatorRunning.to_string());
    assert_eq!(fs::read(&w.save).unwrap(), b"cheated progress");
}

fn gate(compatibility: StateCompatibility, try_unknown: bool) -> StateRestoreGate {
    StateRestoreGate {
        compatibility,
        try_unknown,
    }
}

fn state_world() -> (World, SaveLocation) {
    let w = world();
    let state = w.save.with_file_name("game.state1");
    fs::write(&state, b"state before cheats").unwrap();
    let at = location(&state, SaveArtifactType::SaveState);
    (w, at)
}

fn options(w: &World) -> SaveRestoreApplyOptions {
    SaveRestoreApplyOptions {
        backup_root: w.dir.path().join("restore-backups"),
        receipt_root: w.dir.path().join("restore-receipts"),
        now_unix_seconds: 600,
    }
}

#[test]
fn a_verified_state_goes_back_and_undo_returns_the_later_one() {
    let (w, at) = state_world();
    let observer = closed(&w);
    protect_now(&w, &at, &observer).unwrap();
    fs::write(&at.path, b"state after cheats").unwrap();
    let entry = newest(&w.root, &at, GAME).unwrap();
    let verified = gate(StateCompatibility::Verified, false);
    let r = StateEmulator::RetroArch;
    assert_eq!(restore_refusal(&entry, r, &observer, Some(&verified)), None);
    let confirmed = preview(&entry, r, &observer, Some(&verified));
    let done = restore(
        &entry,
        &confirmed,
        r,
        &observer,
        Some(&verified),
        &options(&w),
    )
    .unwrap();
    assert!(!done.opened_during_restore);
    assert_eq!(fs::read(&at.path).unwrap(), b"state before cheats");
    // Its Undo is listed with the others and returns the later state.
    let o = options(&w);
    let receipts = list_single_file_restore_receipts(&o.receipt_root, &o.backup_root);
    assert_eq!(receipts.len(), 1);
    undo(&receipts[0], r, &observer).unwrap();
    assert_eq!(fs::read(&at.path).unwrap(), b"state after cheats");
}

#[test]
fn an_unknown_state_needs_try_restore_and_an_incompatible_or_ungated_one_is_never_written() {
    let (w, at) = state_world();
    let observer = closed(&w);
    protect_now(&w, &at, &observer).unwrap();
    fs::write(&at.path, b"state after cheats").unwrap();
    let entry = newest(&w.root, &at, GAME).unwrap();
    let r = StateEmulator::RetroArch;
    let unknown = || StateCompatibility::Unknown("no record".into());
    let tried = gate(unknown(), true);
    // A preview confirmed with Try restore, applied with a gate decided again.
    let good = preview(&entry, r, &observer, Some(&tried));
    assert!(good.ready(), "{:?}", good.refusals);
    for (state, says) in [
        (Some(gate(unknown(), false)), "Try restore"),
        (
            Some(gate(
                StateCompatibility::Incompatible("another core".into()),
                true,
            )),
            "another core",
        ),
        (None, "compatibility checks"),
    ] {
        let why = restore_refusal(&entry, r, &observer, state.as_ref()).unwrap();
        assert!(why.contains(says), "{why}");
        let refused = restore(&entry, &good, r, &observer, state.as_ref(), &options(&w));
        assert!(
            matches!(refused, Err(SaveRestoreError::Refused(_))),
            "{refused:?}"
        );
        assert_eq!(fs::read(&at.path).unwrap(), b"state after cheats");
        assert!(!options(&w).backup_root.exists());
    }
    // Try restore itself: backed up first, put back, and undoable.
    restore(&entry, &good, r, &observer, Some(&tried), &options(&w)).unwrap();
    assert_eq!(fs::read(&at.path).unwrap(), b"state before cheats");
    let o = options(&w);
    let receipts = list_single_file_restore_receipts(&o.receipt_root, &o.backup_root);
    undo(&receipts[0], r, &observer).unwrap();
    assert_eq!(fs::read(&at.path).unwrap(), b"state after cheats");
}

fn retroarch_root(
    folder: &Path,
    id: &str,
) -> crate::persistent_state_inventory::PersistentStateRoot {
    // As the SRAM-origin inventory adds RetroArch's saves folder.
    let mut root = crate::persistent_state_inventory::PersistentStateRoot::configured(
        StateEmulator::RetroArch,
        folder,
        Some(crate::persistent_state_inventory::PersistentStateType::NativeSave),
    );
    root.installation = Some(crate::persistent_state_inventory::StateInstallation {
        installation_id: id.into(),
        executable: None,
        version: None,
        profile: None,
        firmware_context: None,
        selected: true,
    });
    root
}

fn among(
    roots: &[crate::persistent_state_inventory::PersistentStateRoot],
    path: &Path,
) -> Result<SaveLocation, String> {
    let inventory = crate::persistent_state_inventory::inventory_persistent_state(roots);
    location_among(
        &inventory,
        StateEmulator::RetroArch,
        path,
        SaveArtifactType::Sram,
    )
}

#[test]
fn a_save_file_is_named_as_the_saves_page_names_it() {
    let w = world();
    let folder = w.save.parent().unwrap();
    let found = among(&[retroarch_root(folder, "retroarch-main")], &w.save).unwrap();
    assert_eq!(found.path, w.save);
    assert_eq!(found.emulator.as_deref(), Some("RetroArch"));
    assert_eq!(found.profile.as_deref(), Some("retroarch-main"));
    assert_eq!(found.provenance, SaveProvenance::ConfiguredPath);
    // A snapshot made with it is restorable from the page: no setup conflict.
    protect_now(&w, &found, &closed(&w)).unwrap();
    let entry = newest(&w.root, &found, GAME).unwrap();
    assert!(entry.compatible(), "{:?}", entry.compatibility_conflicts);
}

#[test]
fn a_file_outside_known_folders_or_under_two_profiles_is_refused() {
    let w = world();
    let folder = w.save.parent().unwrap();
    let elsewhere = w.dir.path().join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    let unknown = among(&[retroarch_root(&elsewhere, "a")], &w.save).unwrap_err();
    assert!(
        unknown.contains("not in a save folder EmuWiz knows"),
        "{unknown}"
    );
    let twice = among(
        &[retroarch_root(folder, "a"), retroarch_root(folder, "b")],
        &w.save,
    );
    assert!(twice.unwrap_err().contains("more than one"));
}

#[test]
fn a_state_is_named_by_the_innermost_root_that_holds_it() {
    let w = world();
    let folder = w.save.parent().unwrap();
    let state = folder.join("states/game.state1");
    let roots = [
        retroarch_root(folder.parent().unwrap(), "outer"),
        retroarch_root(folder, "inner"),
    ];
    let found = state_location(&roots, StateEmulator::RetroArch, &state);
    assert_eq!(found.profile.as_deref(), Some("inner"));
    assert_eq!(found.artifact_type, SaveArtifactType::SaveState);
    let loose = state_location(
        &roots,
        StateEmulator::RetroArch,
        Path::new("/other/x.state"),
    );
    assert_eq!(loose.profile, None);
}

#[test]
fn a_snapshot_from_another_profile_is_not_reused_and_a_new_one_is_made() {
    let w = world();
    let observer = closed(&w);
    let mut old = sram(&w);
    old.profile = Some("old-profile".into());
    let Protection::Made(first) = protect_now(&w, &old, &observer).unwrap() else {
        panic!("first protection")
    };
    // Same file, same bytes, but the remembered profile changed.
    let now = sram(&w);
    let second = protect_now(&w, &now, &observer).unwrap();
    let Protection::Made(second) = second else {
        panic!("reused a snapshot from another profile: {second:?}")
    };
    assert_ne!(second, first);
    let entry = newest(&w.root, &now, GAME).unwrap();
    assert_eq!(entry.snapshot, second);
    assert!(entry.compatible());
    // Another emulator name: not reused either.
    let mut other = sram(&w);
    other.emulator = Some("Other".into());
    assert!(matches!(
        protect_now(&w, &other, &observer).unwrap(),
        Protection::Made(_)
    ));
}

#[test]
fn a_save_with_any_doubt_is_refused_and_an_unlisted_one_says_so() {
    let w = world();
    let folder = w.save.parent().unwrap();
    let mut inventory =
        crate::persistent_state_inventory::inventory_persistent_state(&[retroarch_root(
            folder,
            "retroarch-main",
        )]);
    let at = |inventory: &crate::persistent_state_inventory::PersistentStateInventory,
              path: &Path| {
        location_among(
            inventory,
            StateEmulator::RetroArch,
            path,
            SaveArtifactType::Sram,
        )
    };
    assert_eq!(at(&inventory, &w.save).unwrap().path, w.save);
    // Changed since EmuWiz saw it (for example by a cheat run): who wrote it
    // is not proved, so it is not named as this game's save.
    let i = inventory
        .records
        .iter()
        .position(|r| r.path == w.save)
        .unwrap();
    inventory.records[i]
        .warnings
        .push("SRAM origin needs review: Save bytes differ from the captured artifact.".into());
    assert!(at(&inventory, &w.save).is_err());
    assert!(
        at(&inventory, &folder.join("elsewhere.srm"))
            .unwrap_err()
            .ends_with(NOT_LISTED)
    );
}

#[test]
fn a_backup_taken_before_cheats_stays_listed_by_its_game_after_the_save_changes() {
    let w = world();
    protect_now(&w, &sram(&w), &closed(&w)).unwrap();
    // The cheat run (or anything else) changes the live save afterwards.
    fs::write(&w.save, b"after cheats").unwrap();
    let listed = backups_for_game(&w.root, "ABC");
    assert_eq!(listed.len(), 1, "found by the game it was kept for");
    assert_eq!(listed[0].manifest.original_save_path, w.save);
    assert_eq!(backup_location(&listed[0]), sram(&w));
    // Never listed for another game.
    assert!(backups_for_game(&w.root, "def").is_empty());
    // A damaged backup is not offered.
    let kept = listed[0]
        .storage_path
        .join("files")
        .join(&listed[0].manifest.artifacts[0].relative_path);
    fs::write(&kept, b"tampered").unwrap();
    assert!(backups_for_game(&w.root, "abc").is_empty());
}

#[test]
fn the_saves_page_finds_backups_without_reading_the_game_file() {
    use std::os::unix::fs::PermissionsExt;
    let w = world();
    protect_now(&w, &sram(&w), &closed(&w)).unwrap();
    fs::write(&w.save, b"after cheats").unwrap();
    // The game file cannot be read at all (as if on storage that must not be
    // read in bulk): any attempt to read it would fail the lookup.
    let library = w.dir.path().join("library");
    fs::create_dir_all(&library).unwrap();
    let content = library.join("game.gb");
    fs::write(&content, vec![0u8; 4 << 20]).unwrap();
    fs::set_permissions(&content, fs::Permissions::from_mode(0o000)).unwrap();
    let game = |verified: Option<&str>, name: &str, platform: &str| CataloguedGame {
        content: library.join(name),
        platform: Some(platform.into()),
        verified_sha256: verified.map(str::to_string),
    };
    // Verified: the recorded cartridge key is the backup's key.
    let found = backups_for_catalogued_game(&w.root, &game(Some("ABC"), "game.gb", "Game Boy"));
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].1, BackupMatch::Verified);
    // No verified identity (disc, unverified): shown, matched by file name.
    let found = backups_for_catalogued_game(&w.root, &game(None, "game.gb", "Game Boy"));
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].1, BackupMatch::ByFileName);
    // Missing file: still found from names alone.
    let found = backups_for_catalogued_game(&w.root, &game(None, "game.cue", "Game Boy"));
    assert_eq!(found.len(), 1);
    // Another game's names or another platform: nothing, and no reads.
    assert!(backups_for_catalogued_game(&w.root, &game(None, "other.gb", "Game Boy")).is_empty());
    assert!(backups_for_catalogued_game(&w.root, &game(None, "game.gb", "NES")).is_empty());
    // A verified cartridge with another key is another game, whatever its
    // name.
    assert!(
        backups_for_catalogued_game(&w.root, &game(Some("def"), "game.gb", "Game Boy")).is_empty()
    );
    fs::set_permissions(&content, fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn play_with_cheats_reads_only_the_local_folder_that_holds_the_save() {
    use std::cell::RefCell;
    let w = world();
    let base = w.save.parent().unwrap().parent().unwrap().to_path_buf();
    let folder = w.save.parent().unwrap().to_path_buf();
    let remote = base.join("remote saves");
    let missing = base.join("unplugged");
    fs::create_dir_all(&remote).unwrap();
    let mount = |point: &Path| {
        format!(
            "2 1 0:2 / {} rw - nfs4 host:/x rw\n",
            point.display().to_string().replace(' ', "\\040")
        )
    };
    let table = format!(
        "1 1 0:1 / / rw - ext4 /dev/a rw\n{}{}",
        mount(&remote),
        mount(&missing)
    );
    let guard = Guard {
        fixed: Some(Mounts::parse(table.as_bytes())),
    };
    let roots = vec![
        retroarch_root(&remote, "remote"),
        retroarch_root(&missing, "unplugged"),
        retroarch_root(&folder, "retroarch-main"),
    ];
    let read: RefCell<Vec<PathBuf>> = RefCell::new(Vec::new());
    let inventory = |roots: &[crate::persistent_state_inventory::PersistentStateRoot]| {
        read.borrow_mut()
            .extend(roots.iter().map(|root| root.path.clone()));
        crate::persistent_state_inventory::inventory_persistent_state(roots)
    };
    let found = location_for_path_among(
        &roots,
        StateEmulator::RetroArch,
        &w.save,
        SaveArtifactType::Sram,
        &guard,
        &inventory,
    )
    .unwrap();
    assert_eq!(found.profile.as_deref(), Some("retroarch-main"));
    assert_eq!(
        *read.borrow(),
        vec![folder.clone()],
        "only the save's own folder"
    );

    // A save on remote storage, or one under a root with remote storage
    // mounted inside it, is refused before any folder is read.
    read.borrow_mut().clear();
    let on_remote = remote.join("game.srm");
    let refused = location_for_path_among(
        &roots,
        StateEmulator::RetroArch,
        &on_remote,
        SaveArtifactType::Sram,
        &guard,
        &inventory,
    )
    .unwrap_err();
    assert!(refused.contains("remote-backed storage"), "{refused}");
    let wide = vec![retroarch_root(&base, "wide")];
    let refused = location_for_path_among(
        &wide,
        StateEmulator::RetroArch,
        &w.save,
        SaveArtifactType::Sram,
        &guard,
        &inventory,
    )
    .unwrap_err();
    assert!(
        refused.contains("other storage is mounted inside"),
        "{refused}"
    );
    assert!(
        read.borrow().is_empty(),
        "nothing read: {:?}",
        read.borrow()
    );
}

#[test]
fn play_with_cheats_finds_a_save_in_retroarchs_own_folder_without_a_remembered_profile() {
    // Regression (EXCALIBUR on a95dcde4): with no remembered RetroArch
    // profile the save in RetroArch's discovered folder was refused as
    // NOT_LISTED, though the Saves page lists it.
    use crate::persistent_state_inventory::{
        PersistentStateRoot, PersistentStateType, inventory_persistent_state,
    };
    let w = world();
    let folder = w.save.parent().unwrap().to_path_buf();
    let guard = Guard {
        fixed: Some(Mounts::parse(
            b"1 1 0:1 / / rw - ext4 /dev/a rw\n".as_slice(),
        )),
    };
    let discovered = PersistentStateRoot::configured(
        StateEmulator::RetroArch,
        folder.clone(),
        Some(PersistentStateType::NativeSave),
    );
    let roots = crate::sram_provenance::with_native_save_root(&[], Some(discovered.clone()));
    let found = location_for_path_among(
        &roots,
        StateEmulator::RetroArch,
        &w.save,
        SaveArtifactType::Sram,
        &guard,
        &inventory_persistent_state,
    )
    .unwrap();
    assert_eq!(found.path, w.save);
    // Without a discovered folder it is still refused, never guessed.
    let none = crate::sram_provenance::with_native_save_root(&[], None);
    let refused = location_for_path_among(
        &none,
        StateEmulator::RetroArch,
        &w.save,
        SaveArtifactType::Sram,
        &guard,
        &inventory_persistent_state,
    )
    .unwrap_err();
    assert!(refused.ends_with(NOT_LISTED), "{refused}");
    // A remembered root for the same folder is not doubled.
    let remembered = [retroarch_root(&folder, "retroarch-main")];
    let both = crate::sram_provenance::with_native_save_root(&remembered, Some(discovered));
    assert_eq!(both.len(), 1);
    assert_eq!(
        both[0].installation.as_ref().unwrap().installation_id,
        "retroarch-main"
    );
}

/// S3 (AIO Collection 2): an ordinary snapshot stays listed by the game
/// recorded when it was taken, after the live save was rewritten by
/// something EmuWiz did not observe; only for that verified game, never by
/// file name, and never once damaged.
#[test]
fn an_ordinary_snapshot_stays_listed_by_its_game_after_the_save_is_rewritten() {
    let w = world();
    let ordinary = create_snapshot(&SaveSnapshotRequest {
        location: sram(&w),
        game_identity: Some(GAME.into()),
        platform: Some("Game Boy".into()),
        storage_root: w.root.clone(),
        available_space_bytes: None,
        snapshot_id: Some("manual".into()),
        now_unix_seconds: Some(1),
        emulator_use: EmulatorUseStatus::NotDetected,
    })
    .unwrap();
    fs::write(&w.save, b"rewritten by something unobserved").unwrap();
    let game = |verified: Option<&str>, name: &str| CataloguedGame {
        content: w.dir.path().join(name),
        platform: Some("Game Boy".into()),
        verified_sha256: verified.map(str::to_string),
    };
    let found = backups_for_catalogued_game(&w.root, &game(Some("ABC"), "game.gb"));
    assert_eq!(found.len(), 1);
    assert_eq!(
        found[0].0.manifest.snapshot_id,
        ordinary.manifest.snapshot_id
    );
    assert_eq!(found[0].1, BackupMatch::Verified);
    assert_eq!(backup_location(&found[0].0), sram(&w));
    // Another verified game, or a game with no verified key (whatever its
    // file name): not offered.
    assert!(backups_for_catalogued_game(&w.root, &game(Some("def"), "game.gb")).is_empty());
    let stem = w.save.file_stem().unwrap().to_string_lossy().into_owned();
    assert!(backups_for_catalogued_game(&w.root, &game(None, &format!("{stem}.gb"))).is_empty());
    // Play with cheats still reuses only its own backups.
    assert!(backups_for_game(&w.root, "ABC").is_empty());
    // A damaged snapshot is not offered.
    let kept = ordinary
        .storage_path
        .join("files")
        .join(&ordinary.manifest.artifacts[0].relative_path);
    fs::write(&kept, b"tampered").unwrap();
    assert!(backups_for_catalogued_game(&w.root, &game(Some("ABC"), "game.gb")).is_empty());
}

/// A scan that cannot tell.
struct CannotTell;
impl QuiescenceProvider for CannotTell {
    fn observe(
        &self,
        _: &crate::save_snapshots::tree_restore::safety::DirectorySaveBinding,
    ) -> crate::save_snapshots::tree_restore::safety::EmulatorQuiescence {
        crate::save_snapshots::tree_restore::safety::EmulatorQuiescence::Unknown
    }
    fn observe_missing_target(
        &self,
        _: &crate::save_snapshots::tree_restore::safety::DirectorySaveBinding,
    ) -> crate::save_snapshots::tree_restore::safety::EmulatorQuiescence {
        crate::save_snapshots::tree_restore::safety::EmulatorQuiescence::Unknown
    }
}

/// While it lives: no kernel leases, and saves count as on a drive EmuWiz
/// cannot watch.
struct Unwatchable;
impl Unwatchable {
    fn new() -> Self {
        crate::memory_card_inventory::restore_guard::LEASES_DISABLED.with(|off| off.set(true));
        crate::save_storage_guard::PRETEND_UNWATCHABLE.with(|on| on.set(true));
        Self
    }
}
impl Drop for Unwatchable {
    fn drop(&mut self) {
        crate::memory_card_inventory::restore_guard::LEASES_DISABLED.with(|off| off.set(false));
        crate::save_storage_guard::PRETEND_UNWATCHABLE.with(|on| on.set(false));
    }
}

#[test]
fn on_a_drive_emuwiz_cannot_watch_play_with_cheats_and_tracking_keep_no_checked_copy() {
    // Owner 2026-12-22: never replace a known-good backup with an uncertain
    // one. Only the person's Create snapshot keeps a checked copy.
    let _drive = Unwatchable::new();
    let w = world();
    let at = sram(&w);
    // Refused as before, but saying why and naming the way out.
    let cheats = protect_now(&w, &at, &CannotTell).unwrap_err();
    let tracking = protect_before_tracking(
        StateEmulator::RetroArch,
        &at,
        GAME,
        &w.root,
        &Guard::default(),
        &CannotTell,
    )
    .unwrap_err();
    for refusal in [cheats, tracking] {
        assert!(
            refusal.contains(crate::save_storage_guard::CANNOT_CHANGE_HERE)
                && refusal.contains(crate::save_storage_guard::COPY_FROM_SAVES_PAGE),
            "{refusal}"
        );
    }
    assert_eq!(snapshots(&w), 0);
    assert!(!crate::save_snapshots::checked_copy_root_beside(&w.root).exists());
}
