use super::*;
use archivefs_core::{
    persistent_state_inventory::StateEmulator,
    save_snapshots::{
        EmulatorUseStatus, SaveLocation, SaveProvenance, SaveSnapshotRequest, create_snapshot,
        tree_restore::safety::{DirectorySaveBinding, EmulatorQuiescence},
    },
};
use tempfile::tempdir;

struct Observed(EmulatorQuiescence);
impl QuiescenceProvider for Observed {
    fn observe(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
        self.0
    }
}

struct World {
    dir: tempfile::TempDir,
    target: SnapshotTarget,
    snapshot: SaveSnapshot,
}

fn world() -> World {
    let dir = tempdir().unwrap();
    let save = dir.path().join("saves/game.srm");
    fs::create_dir_all(save.parent().unwrap()).unwrap();
    fs::write(&save, b"good").unwrap();
    let location = SaveLocation {
        path: save.clone(),
        emulator: Some("RetroArch".into()),
        profile: Some("p".into()),
        artifact_type: SaveArtifactType::Sram,
        provenance: SaveProvenance::EmulatorProfile,
    };
    let snapshot = create_snapshot(&SaveSnapshotRequest {
        location: location.clone(),
        game_identity: Some("LooseRomSha256:abc".into()),
        platform: Some("Game Boy".into()),
        storage_root: dir.path().join("snapshots"),
        available_space_bytes: Some(1 << 20),
        snapshot_id: Some("s1".into()),
        now_unix_seconds: Some(100),
        emulator_use: EmulatorUseStatus::NotDetected,
    })
    .unwrap();
    fs::write(&save, b"later progress").unwrap();
    World {
        target: SnapshotTarget {
            location,
            emulator: StateEmulator::RetroArch,
            game_identity: "LooseRomSha256:abc".into(),
            platform: "Game Boy".into(),
            owner_unproven: false,
        },
        snapshot,
        dir,
    }
}

fn dirs(w: &World) -> Dirs {
    Dirs {
        backup_root: w.dir.path().join("backups"),
        receipt_root: w.dir.path().join("receipts"),
        record_root: w.dir.path().join("records"),
    }
}

fn prepared(w: &World, state: EmulatorQuiescence) -> Result<Box<Preview>, String> {
    match run_with(
        Job::Prepare {
            snapshot: Box::new(w.snapshot.clone()),
            target: Box::new(w.target.clone()),
            records: dirs(w).record_root,
            working_copy: None,
        },
        &Observed(state),
    ) {
        Outcome::Prepared(result) => result,
        _ => unreachable!(),
    }
}

#[test]
fn preview_describes_the_change_and_changes_nothing() {
    let w = world();
    let preview = prepared(&w, EmulatorQuiescence::Closed).unwrap();
    assert!(preview.preflight.ready());
    assert!(!preview.identical);
    assert_eq!(preview.current_bytes, Some(14));
    assert_eq!(preview.snapshot_bytes, 4);
    assert_eq!(
        fs::read(&w.target.location.path).unwrap(),
        b"later progress"
    );
    assert!(!dirs(&w).backup_root.exists());
}

#[test]
fn preview_shows_why_it_is_blocked_while_the_emulator_runs() {
    let w = world();
    let preview = prepared(&w, EmulatorQuiescence::Running).unwrap();
    assert!(!preview.preflight.ready());
    assert!(!preview.preflight.refusals.is_empty());
}

#[test]
fn preview_refuses_a_snapshot_of_another_game_or_a_damaged_snapshot() {
    let mut w = world();
    w.target.game_identity = "LooseRomSha256:other".into();
    assert!(
        prepared(&w, EmulatorQuiescence::Closed)
            .unwrap_err()
            .contains("not recorded")
    );
    let w = world();
    fs::write(w.snapshot.storage_path.join("files/game.srm"), b"tampered").unwrap();
    assert!(
        prepared(&w, EmulatorQuiescence::Closed)
            .unwrap_err()
            .contains("checksums")
    );
    let mut w = world();
    w.target.location.artifact_type = SaveArtifactType::Other;
    assert!(prepared(&w, EmulatorQuiescence::Closed).is_err());
}

#[test]
fn confirmed_restore_then_undo_round_trips_and_is_found_after_restart() {
    let w = world();
    let preview = prepared(&w, EmulatorQuiescence::Closed).unwrap();
    let Outcome::Applied { result, .. } = run_with(
        Job::Apply {
            preview,
            dirs: dirs(&w),
        },
        &Observed(EmulatorQuiescence::Closed),
    ) else {
        unreachable!()
    };
    let (receipt, opened) = result.unwrap();
    assert!(!opened);
    let save = &w.target.location.path;
    assert_eq!(fs::read(save).unwrap(), b"good");
    // A fresh session finds the Undo from the journal alone.
    let found = undoable_receipt(&dirs(&w).receipt_root, &dirs(&w).backup_root, save).unwrap();
    assert_eq!(found.transaction_id, receipt.transaction_id);
    let Outcome::Undone { result, .. } = run_with(
        Job::Undo {
            receipt: found,
            target: Box::new(w.target.clone()),
        },
        &Observed(EmulatorQuiescence::Closed),
    ) else {
        unreachable!()
    };
    assert!(!result.unwrap());
    assert_eq!(fs::read(save).unwrap(), b"later progress");
}

#[test]
fn apply_rechecks_closure_and_writes_nothing_when_the_emulator_started() {
    let w = world();
    let preview = prepared(&w, EmulatorQuiescence::Closed).unwrap();
    let Outcome::Applied { result, .. } = run_with(
        Job::Apply {
            preview,
            dirs: dirs(&w),
        },
        &Observed(EmulatorQuiescence::Running),
    ) else {
        unreachable!()
    };
    assert!(result.unwrap_err().contains("Nothing was changed"));
    assert_eq!(
        fs::read(&w.target.location.path).unwrap(),
        b"later progress"
    );
}

#[test]
fn undo_is_not_offered_once_the_save_has_changed_again() {
    let w = world();
    let preview = prepared(&w, EmulatorQuiescence::Closed).unwrap();
    let _ = run_with(
        Job::Apply {
            preview,
            dirs: dirs(&w),
        },
        &Observed(EmulatorQuiescence::Closed),
    );
    fs::write(&w.target.location.path, b"played again").unwrap();
    assert!(
        undoable_receipt(
            &dirs(&w).receipt_root,
            &dirs(&w).backup_root,
            &w.target.location.path
        )
        .is_none()
    );
}

#[test]
fn an_unconfirmable_preview_cannot_be_applied() {
    let w = world();
    let preview = prepared(&w, EmulatorQuiescence::Unknown).unwrap();
    let Outcome::Applied { result, .. } = run_with(
        Job::Apply {
            preview,
            dirs: dirs(&w),
        },
        &Observed(EmulatorQuiescence::Closed),
    ) else {
        unreachable!()
    };
    assert!(result.is_err());
    assert_eq!(
        fs::read(&w.target.location.path).unwrap(),
        b"later progress"
    );
}

#[test]
fn an_orphan_receipt_does_not_hide_the_real_undo_and_a_forged_one_is_ignored() {
    let w = world();
    let preview = prepared(&w, EmulatorQuiescence::Closed).unwrap();
    let _ = run_with(
        Job::Apply {
            preview,
            dirs: dirs(&w),
        },
        &Observed(EmulatorQuiescence::Closed),
    );
    let d = dirs(&w);
    let real = fs::read_dir(&d.receipt_root)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    // A newer receipt for a restore that never published.
    let mut orphan: serde_json::Value = serde_json::from_slice(&fs::read(&real).unwrap()).unwrap();
    orphan["transaction_id"] = "save-restore-999-orphan".into();
    orphan["applied_unix_seconds"] = 999.into();
    orphan["post_restore_actual_sha256"] = "0".repeat(64).into();
    fs::write(
        d.receipt_root.join("save-restore-999-orphan.json"),
        orphan.to_string(),
    )
    .unwrap();
    // A forged receipt aimed at a backup outside the backup root.
    let mut forged = orphan.clone();
    forged["transaction_id"] = "save-restore-998-forged".into();
    forged["applied_unix_seconds"] = 998.into();
    forged["backup_snapshot_path"] = w
        .dir
        .path()
        .join("snapshots")
        .to_string_lossy()
        .to_string()
        .into();
    fs::write(
        d.receipt_root.join("save-restore-998-forged.json"),
        forged.to_string(),
    )
    .unwrap();
    let found = undoable_receipt(&d.receipt_root, &d.backup_root, &w.target.location.path).unwrap();
    assert_eq!(
        found.transaction_id,
        real.file_stem().unwrap().to_str().unwrap()
    );
    assert!(
        archivefs_core::save_snapshots::list_single_file_restore_receipts(
            &d.receipt_root,
            &d.backup_root
        )
        .iter()
        .all(|receipt| !receipt.transaction_id.contains("forged"))
    );
}

/// A pre-cheat save state; `recorded` when EmuWiz saw its RetroArch build
/// and core make it.
const GAME_KEY: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";

fn state_world(recorded: bool) -> (World, PathBuf, PathBuf) {
    use archivefs_core::save_library::state_origin::{self, StateOrigin};
    let mut w = world();
    let exe = w.dir.path().join("retroarch");
    let core = w.dir.path().join("gambatte_libretro.so");
    fs::write(&exe, b"retroarch 1.21.0").unwrap();
    fs::write(&core, b"gambatte").unwrap();
    let state = w.dir.path().join("states/game.state1");
    fs::create_dir_all(state.parent().unwrap()).unwrap();
    fs::write(&state, b"state before cheats").unwrap();
    if recorded {
        let made = state_origin::as_installed_now(&StateOrigin {
            emulator: StateEmulator::RetroArch,
            emulator_version: Some("1.21.0".into()),
            emulator_executable: Some(exe.clone()),
            emulator_build_sha256: None,
            core_path: Some(core.clone()),
            core_sha256: None,
            core_library_name: Some("Gambatte".into()),
            core_version: None,
        })
        .unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let n = state_origin::record_after_run(
            &dirs(&w).record_root,
            std::slice::from_ref(&state),
            &made,
            Some(GAME_KEY),
            false,
            now - 60,
            now + 1,
        )
        .unwrap();
        assert_eq!(n, 1);
        state_origin::record_last_launch(&dirs(&w).record_root, GAME_KEY, &made, now).unwrap();
    }
    let location = SaveLocation {
        path: state.clone(),
        emulator: Some("RetroArch".into()),
        profile: Some("p".into()),
        artifact_type: SaveArtifactType::SaveState,
        provenance: SaveProvenance::EmulatorProfile,
    };
    w.snapshot = create_snapshot(&SaveSnapshotRequest {
        location: location.clone(),
        game_identity: Some(format!("LooseRomSha256:{GAME_KEY}")),
        platform: Some("Game Boy".into()),
        storage_root: w.dir.path().join("snapshots"),
        available_space_bytes: Some(1 << 20),
        snapshot_id: Some("pre-cheat-1-0".into()),
        now_unix_seconds: Some(100),
        emulator_use: EmulatorUseStatus::NotDetected,
    })
    .unwrap();
    fs::write(&state, b"state after cheats").unwrap();
    w.target.location = location;
    w.target.game_identity = format!("LooseRomSha256:{GAME_KEY}");
    (w, exe, core)
}

fn apply_and_undo(w: &World, preview: Box<Preview>) {
    let Outcome::Applied { result, .. } = run_with(
        Job::Apply {
            preview,
            dirs: dirs(w),
        },
        &Observed(EmulatorQuiescence::Closed),
    ) else {
        unreachable!()
    };
    result.unwrap();
    let state = &w.target.location.path;
    assert_eq!(fs::read(state).unwrap(), b"state before cheats");
    let found = undoable_receipt(&dirs(w).receipt_root, &dirs(w).backup_root, state).unwrap();
    let Outcome::Undone { result, .. } = run_with(
        Job::Undo {
            receipt: found,
            target: Box::new(w.target.clone()),
        },
        &Observed(EmulatorQuiescence::Closed),
    ) else {
        unreachable!()
    };
    result.unwrap();
    assert_eq!(fs::read(state).unwrap(), b"state after cheats");
}

#[test]
fn a_state_made_by_the_installed_build_is_restored_and_undone_from_the_page() {
    let (w, _, _) = state_world(true);
    assert!(restorable(&w.target));
    let preview = prepared(&w, EmulatorQuiescence::Closed).unwrap();
    assert!(
        preview.preflight.ready(),
        "{:?}",
        preview.preflight.refusals
    );
    assert_eq!(preview.state, Some(StateCompatibility::Verified));
    assert_eq!(confirm_text(preview.state.as_ref()), "Confirm restore");
    apply_and_undo(&w, preview);
}

#[test]
fn a_state_emuwiz_did_not_see_made_is_offered_as_try_restore_and_undone() {
    let (w, _, _) = state_world(false);
    let preview = prepared(&w, EmulatorQuiescence::Closed).unwrap();
    assert!(
        matches!(&preview.state, Some(StateCompatibility::Unknown(why)) if why.contains("did not see")),
        "{:?}",
        preview.state
    );
    assert!(
        preview.preflight.ready(),
        "{:?}",
        preview.preflight.refusals
    );
    assert_eq!(confirm_text(preview.state.as_ref()), "Try restore");
    apply_and_undo(&w, preview);
}

#[test]
fn a_verified_preview_is_not_applied_once_retroarch_or_its_core_changed() {
    for change_core in [false, true] {
        let (w, exe, core) = state_world(true);
        // A preview made while the build was the same...
        let good = prepared(&w, EmulatorQuiescence::Closed).unwrap();
        assert_eq!(good.state, Some(StateCompatibility::Verified));
        fs::write(if change_core { &core } else { &exe }, b"updated").unwrap();
        // ...is refused at the write, since Try restore was never chosen.
        let Outcome::Applied { result, .. } = run_with(
            Job::Apply {
                preview: good,
                dirs: dirs(&w),
            },
            &Observed(EmulatorQuiescence::Closed),
        ) else {
            unreachable!()
        };
        let refused = result.unwrap_err();
        assert!(refused.contains("Try restore"), "{refused}");
        assert_eq!(
            fs::read(&w.target.location.path).unwrap(),
            b"state after cheats"
        );
        assert!(!dirs(&w).backup_root.exists());
        // A new preview says why, and offers Try restore.
        let again = prepared(&w, EmulatorQuiescence::Closed).unwrap();
        assert!(matches!(again.state, Some(StateCompatibility::Unknown(_))));
        assert_eq!(confirm_text(again.state.as_ref()), "Try restore");
    }
}

#[test]
fn a_backup_taken_before_cheats_is_listed_by_its_game_restored_and_undone() {
    let mut w = world();
    let save = w.target.location.path.clone();
    fs::write(&save, b"before cheats").unwrap();
    // A disc or unverified game: no verified cartridge evidence, and its
    // launch file is never read (here it does not even exist), so opening the
    // Saves page reads no game content.
    let stem = save.file_stem().unwrap().to_string_lossy().into_owned();
    let game = archivefs_core::save_library::pre_cheat::CataloguedGame {
        content: w.dir.path().join("library").join(format!("{stem}.cue")),
        platform: Some("Game Boy".into()),
        verified_sha256: None,
    };
    assert!(!game.content.exists());
    let backup = create_snapshot(&SaveSnapshotRequest {
        location: w.target.location.clone(),
        game_identity: Some(format!("LooseRomSha256:{}", "e".repeat(64))),
        platform: Some("Game Boy".into()),
        storage_root: w.dir.path().join("snapshots"),
        available_space_bytes: Some(1 << 20),
        snapshot_id: Some("pre-cheat-200-0".into()),
        now_unix_seconds: Some(200),
        emulator_use: EmulatorUseStatus::NotDetected,
    })
    .unwrap();
    // The cheat run changed the save: it is no longer listed as the game's.
    fs::write(&save, b"after cheats").unwrap();
    let root = w.dir.path().join("snapshots");
    let listed = super::super::save_snapshots::pre_cheat_backups(&root, &game, &[]);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].0.storage_path, backup.storage_path);
    // Shown, but as matched by file name only, never as verified.
    assert_eq!(
        listed[0].1,
        archivefs_core::save_library::pre_cheat::BackupMatch::ByFileName
    );
    let listed: Vec<_> = listed.into_iter().map(|(s, _)| s).collect();
    // A live save that lists its own history hides the duplicate.
    assert!(
        super::super::save_snapshots::pre_cheat_backups(&root, &game, &[w.target.clone()])
            .is_empty()
    );
    // Restored to the place it was kept from, with its owner unproved, then
    // undone: the current file is backed up first and comes back.
    let target = super::super::save_snapshots::backup_target(&listed[0]);
    assert!(target.owner_unproven);
    assert_eq!(target.location.path, save);
    w.snapshot = listed[0].clone();
    w.target = target;
    let preview = prepared(&w, EmulatorQuiescence::Closed).unwrap();
    let Outcome::Applied { result, .. } = run_with(
        Job::Apply {
            preview,
            dirs: dirs(&w),
        },
        &Observed(EmulatorQuiescence::Closed),
    ) else {
        unreachable!()
    };
    result.unwrap();
    assert_eq!(fs::read(&save).unwrap(), b"before cheats");
    // After a restart the Saves page has only the journal: a fresh listing of
    // the backups taken before cheats finds the persisted Undo for that save.
    let (receipts, backups) = (dirs(&w).receipt_root, dirs(&w).backup_root);
    let relisted = super::super::save_snapshots::pre_cheat_backups(&root, &game, &[]);
    let mut undo = super::super::save_snapshots::pre_cheat_undo(
        &relisted,
        Some((receipts.as_path(), backups.as_path())),
    );
    assert_eq!(undo.len(), 1);
    let found = undo.remove(&save).expect("Undo found after restart");
    assert!(super::super::save_snapshots::pre_cheat_undo(&relisted, None).is_empty());
    let Outcome::Undone { result, .. } = run_with(
        Job::Undo {
            receipt: found,
            target: Box::new(w.target.clone()),
        },
        &Observed(EmulatorQuiescence::Closed),
    ) else {
        unreachable!()
    };
    result.unwrap();
    assert_eq!(fs::read(&save).unwrap(), b"after cheats");
    // An undone restore is not offered again.
    assert!(
        super::super::save_snapshots::pre_cheat_undo(
            &relisted,
            Some((receipts.as_path(), backups.as_path()))
        )
        .is_empty()
    );
}

#[test]
fn a_state_matched_by_file_name_never_becomes_verified() {
    // Owner 2026-12-03: a file-name match is kept apart from identity, in the
    // backup too. Here EmuWiz even recorded these exact bytes for the game,
    // so a backup bound to its verified key would be Verified: one made from
    // a file-name match records no identity and stays Try restore through
    // backup, restore, Undo, a manual choice and a reload.
    use archivefs_core::save_library::state_names::{Associations, FilenameMatch};
    let (mut w, _, _) = state_world(true);
    let state = w.target.location.path.clone();
    fs::write(&state, b"state before cheats").unwrap();
    w.target.game_identity = String::new();
    w.target.owner_unproven = true;
    assert_eq!(
        super::super::save_snapshots::recorded_identity(&w.target),
        None
    );
    w.snapshot = create_snapshot(&SaveSnapshotRequest {
        location: w.target.location.clone(),
        game_identity: super::super::save_snapshots::recorded_identity(&w.target),
        platform: Some("Game Boy".into()),
        storage_root: w.dir.path().join("snapshots"),
        available_space_bytes: Some(1 << 20),
        snapshot_id: Some("names-1".into()),
        now_unix_seconds: Some(300),
        emulator_use: EmulatorUseStatus::NotDetected,
    })
    .unwrap();
    assert_eq!(w.snapshot.manifest.game_identity, None);
    fs::write(&state, b"state after cheats").unwrap();
    let unknown = |w: &World| {
        let preview = prepared(w, EmulatorQuiescence::Closed).unwrap();
        assert!(
            matches!(&preview.state, Some(StateCompatibility::Unknown(why)) if why.contains("verified key")),
            "{:?}",
            preview.state
        );
        assert_eq!(confirm_text(preview.state.as_ref()), "Try restore");
        preview
    };
    // Listed for the file-name target, never for a game's verified key.
    let listing =
        archivefs_core::save_snapshots::history::list_snapshots(&w.dir.path().join("snapshots"));
    let named = archivefs_core::save_snapshots::history::history_for_location(
        &listing,
        &w.target.location,
        "",
    );
    assert!(
        named
            .iter()
            .any(|e| e.snapshot.manifest.snapshot_id == "names-1")
    );
    let keyed = archivefs_core::save_snapshots::history::history_for_location(
        &listing,
        &w.target.location,
        &format!("LooseRomSha256:{GAME_KEY}"),
    );
    assert!(
        keyed
            .iter()
            .all(|e| e.snapshot.manifest.snapshot_id != "names-1")
    );
    // Restore and Undo work, and the backup is still unverified after both.
    apply_and_undo(&w, unknown(&w));
    unknown(&w);
    // A remembered manual choice, reloaded, changes the listing only.
    let path = w.dir.path().join("state-associations.json");
    let mut names = Associations::default();
    names.choose(&state, 7);
    names.save(&path).unwrap();
    let games = [archivefs_core::save_library::state_names::Candidate {
        id: 7,
        content: w.dir.path().join("roms/other.gb"),
        members: Vec::new(),
    }];
    assert_eq!(
        Associations::load(&path).game_for(&state, &games),
        FilenameMatch::Unique(7)
    );
    unknown(&w);
    // A reloaded snapshot listing still records no identity.
    let reloaded =
        archivefs_core::save_snapshots::history::list_snapshots(&w.dir.path().join("snapshots"));
    assert!(
        reloaded
            .snapshots
            .iter()
            .filter(|s| s.manifest.snapshot_id == "names-1")
            .all(|s| s.manifest.game_identity.is_none())
    );
}

fn applied(w: &World) -> SaveRestoreReceipt {
    let preview = prepared(w, EmulatorQuiescence::Closed).unwrap();
    let Outcome::Applied { result, .. } = run_with(
        Job::Apply {
            preview,
            dirs: dirs(w),
        },
        &Observed(EmulatorQuiescence::Closed),
    ) else {
        unreachable!()
    };
    *result.unwrap().0
}

fn undone(w: &World, receipt: &SaveRestoreReceipt) -> Result<bool, String> {
    let Outcome::Undone { result, .. } = run_with(
        Job::Undo {
            receipt: Box::new(receipt.clone()),
            target: Box::new(w.target.clone()),
        },
        &Observed(EmulatorQuiescence::Closed),
    ) else {
        unreachable!()
    };
    result
}

fn offered_after_play(w: &World) -> Option<Box<SaveRestoreReceipt>> {
    played_since_receipt(
        &dirs(w).receipt_root,
        &dirs(w).backup_root,
        &w.target.location.path,
    )
}

/// Restore, Undo, then play on: the finished Undo is never offered again,
/// so its older save can never be put over the new progress.
#[test]
fn a_restore_whose_undo_finished_is_never_offered_after_more_play() {
    let w = world();
    let receipt = applied(&w);
    undone(&w, &receipt).unwrap();
    assert_eq!(
        fs::read(&w.target.location.path).unwrap(),
        b"later progress"
    );
    fs::write(&w.target.location.path, b"played on after the undo").unwrap();
    assert!(offered_after_play(&w).is_none());
}

/// Restore, an Undo that fails before it changes the save, then play on:
/// that restore is still offered, through the played-since step.
#[test]
fn a_restore_whose_undo_failed_is_still_offered_after_more_play() {
    let w = world();
    let receipt = applied(&w);
    let backup = receipt
        .backup_snapshot_path
        .as_ref()
        .unwrap()
        .join("files/game.srm");
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&backup, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&backup, b"not the backup").unwrap();
    assert!(undone(&w, &receipt).is_err());
    assert_eq!(fs::read(&w.target.location.path).unwrap(), b"good");
    fs::write(&w.target.location.path, b"played on").unwrap();
    let offered = offered_after_play(&w).expect("the failed Undo is still offered");
    assert_eq!(offered.transaction_id, receipt.transaction_id);
}

/// Restore, Undo, the same restore again, then play: the new restore is
/// offered (a finished Undo of an earlier restore never hides a later one).
#[test]
fn the_same_restore_again_after_an_undo_is_offered() {
    let w = world();
    let first = applied(&w);
    undone(&w, &first).unwrap();
    // A new second, so the second restore gets its own record.
    let started = now();
    while now() == started {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let again = applied(&w);
    assert_ne!(again.transaction_id, first.transaction_id);
    assert_eq!(fs::read(&w.target.location.path).unwrap(), b"good");
    fs::write(&w.target.location.path, b"played on").unwrap();
    let offered = offered_after_play(&w).expect("the later restore is offered");
    assert_eq!(offered.transaction_id, again.transaction_id);
}

/// A restore an older EmuWiz undid (it left `.undone` alone, after its Undo
/// finished), played since: never offered again after the upgrade.
#[test]
fn a_restore_an_older_version_undid_is_not_offered_after_more_play() {
    let w = world();
    let receipt = applied(&w);
    // The record as dev.10.3 and dev.10.4 leave it after their Undo.
    fs::write(&w.target.location.path, b"later progress").unwrap();
    fs::write(receipt.receipt_path.with_extension("undone"), b"").unwrap();
    assert!(
        !receipt
            .receipt_path
            .with_extension("undo-not-finished")
            .exists()
    );
    fs::write(&w.target.location.path, b"played on").unwrap();
    assert!(offered_after_play(&w).is_none());
}

/// A finished Undo leaves exactly the record an older EmuWiz leaves, so an
/// older version reading it behaves as it does today.
#[test]
fn a_finished_undo_leaves_the_record_older_versions_know() {
    let w = world();
    let receipt = applied(&w);
    undone(&w, &receipt).unwrap();
    assert!(receipt.receipt_path.with_extension("undone").is_file());
    assert!(
        !receipt
            .receipt_path
            .with_extension("undo-not-finished")
            .exists()
    );
}

/// An Undo that put the earlier save back but could not record it is
/// settled the next time the page sees the save holding those bytes, and is
/// then not offered after more play.
#[test]
fn an_unrecorded_finished_undo_is_settled_from_the_save() {
    let w = world();
    let receipt = applied(&w);
    // As a crash after the rename leaves it: both records, earlier bytes back.
    fs::write(receipt.receipt_path.with_extension("undone"), b"").unwrap();
    fs::write(
        receipt.receipt_path.with_extension("undo-not-finished"),
        b"",
    )
    .unwrap();
    fs::write(&w.target.location.path, b"later progress").unwrap();
    assert!(
        offered_after_play(&w).is_none(),
        "the save is the earlier one"
    );
    assert!(
        !receipt
            .receipt_path
            .with_extension("undo-not-finished")
            .exists()
    );
    fs::write(&w.target.location.path, b"played on").unwrap();
    assert!(offered_after_play(&w).is_none());
}
