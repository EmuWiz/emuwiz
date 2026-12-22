//! Snapshots of a save on a drive where EmuWiz cannot tell whether the game
//! is open (owner 2026-12-22). These pretend the drive is such a drive and
//! turn kernel leases off for the test's thread, so they mean the same on
//! every runner.
use super::history::{
    create_snapshot_observed, create_snapshot_observed_or_checked_copy, list_snapshots,
    list_snapshots_and_checked_copies,
};
use super::*;
use crate::persistent_state_inventory::StateEmulator;
use crate::save_snapshots::tree_restore::safety::{
    DirectorySaveBinding, EmulatorQuiescence, QuiescenceProvider,
};
use std::cell::RefCell;
use tempfile::tempdir;

thread_local! {
    /// Runs after the first reading, before the copy.
    pub(crate) static BETWEEN_READS: RefCell<Option<Box<dyn FnMut()>>> =
        const { RefCell::new(None) };
    /// Runs after the copy, before the second reading.
    pub(crate) static AFTER_COPY: RefCell<Option<Box<dyn FnMut()>>> =
        const { RefCell::new(None) };
}

/// A process scan with a fixed answer.
struct Scan(EmulatorQuiescence);
impl QuiescenceProvider for Scan {
    fn observe(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
        self.0
    }
    fn observe_missing_target(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
        self.0
    }
}

/// While it lives: no kernel leases, and the drive counts as one EmuWiz
/// cannot watch (`unwatchable`). Everything back even when a test fails.
struct Drive;
impl Drive {
    fn unwatchable(unwatchable: bool) -> Self {
        crate::memory_card_inventory::restore_guard::LEASES_DISABLED.with(|off| off.set(true));
        crate::save_storage_guard::PRETEND_UNWATCHABLE.with(|on| on.set(unwatchable));
        Self
    }
}
impl Drop for Drive {
    fn drop(&mut self) {
        crate::memory_card_inventory::restore_guard::LEASES_DISABLED.with(|off| off.set(false));
        crate::save_storage_guard::PRETEND_UNWATCHABLE.with(|on| on.set(false));
        BETWEEN_READS.with(|hook| *hook.borrow_mut() = None);
        AFTER_COPY.with(|hook| *hook.borrow_mut() = None);
    }
}

static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn request(save: &Path, root: &Path, artifact_type: SaveArtifactType) -> SaveSnapshotRequest {
    SaveSnapshotRequest {
        location: SaveLocation {
            path: save.to_path_buf(),
            emulator: Some("RetroArch".into()),
            profile: None,
            artifact_type,
            provenance: SaveProvenance::UserSpecified,
        },
        game_identity: Some("game".into()),
        platform: Some("snes".into()),
        storage_root: root.to_path_buf(),
        available_space_bytes: None,
        // Each its own, so a second snapshot of the same save is not refused
        // as already there before the check under test runs.
        snapshot_id: Some(format!(
            "test-{}",
            NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        )),
        now_unix_seconds: Some(1_000),
        emulator_use: EmulatorUseStatus::Unknown,
    }
}

fn snapshot(
    emulator: StateEmulator,
    save: &Path,
    root: &Path,
    scan: EmulatorQuiescence,
) -> Result<SaveSnapshot, SaveSnapshotError> {
    let artifact_type = if save.is_dir() {
        SaveArtifactType::SaveDirectory
    } else {
        SaveArtifactType::Other
    };
    // The Create snapshot button's call.
    create_snapshot_observed_or_checked_copy(
        emulator,
        request(save, root, artifact_type),
        &Scan(scan),
    )
}

/// Everything kept in either store, partial folders included.
fn kept(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for store in [root.to_path_buf(), checked_copy_root_beside(root)] {
        if let Ok(entries) = fs::read_dir(store.join("game")) {
            found.extend(entries.map(|entry| entry.unwrap().path()));
        }
    }
    found.sort();
    found
}

#[test]
fn a_save_emuwiz_cannot_watch_is_backed_up_checked_and_marked_for_good() {
    let _drive = Drive::unwatchable(true);
    let dir = tempdir().unwrap();
    let save = dir.path().join("Game.srm");
    fs::write(&save, b"battery").unwrap();
    let root = dir.path().join("snapshots");

    let made = snapshot(
        StateEmulator::RetroArch,
        &save,
        &root,
        EmulatorQuiescence::Unknown,
    )
    .expect("a save that can be read safely is backed up");
    assert!(made.manifest.made_while_unsure);
    verify_snapshot(&made).unwrap();
    assert_eq!(
        fs::read(made.storage_path.join("files").join("Game.srm")).unwrap(),
        b"battery"
    );
    // Kept in its own store, marked; the Save pages list it from there.
    assert!(
        made.storage_path
            .starts_with(checked_copy_root_beside(&root))
    );
    let listed = list_snapshots_and_checked_copies(&root);
    assert_eq!(listed.snapshots.len(), 1);
    assert!(listed.snapshots[0].manifest.made_while_unsure);
    // Only read: the save is unchanged.
    assert_eq!(fs::read(&save).unwrap(), b"battery");
    // Kept like any snapshot the person made: never automatic, never pruned.
    assert!(!destination::is_automatic(&listed.snapshots[0]));
    assert_eq!(
        destination::prune(
            &checked_copy_root_beside(&root),
            listed.snapshots.clone(),
            1,
            None
        ),
        0
    );
    assert_eq!(kept(&root).len(), 1);
}

#[test]
fn a_save_folder_is_backed_up_only_if_every_file_stays_the_same() {
    let _drive = Drive::unwatchable(true);
    let dir = tempdir().unwrap();
    let save = dir.path().join("SAVEDATA");
    fs::create_dir_all(save.join("sub")).unwrap();
    fs::write(save.join("DATA.BIN"), b"one").unwrap();
    fs::write(save.join("sub/ICON0.PNG"), b"two").unwrap();
    let root = dir.path().join("snapshots");

    let made = snapshot(
        StateEmulator::RetroArch,
        &save,
        &root,
        EmulatorQuiescence::Unknown,
    )
    .expect("an unchanged folder is backed up");
    assert!(made.manifest.made_while_unsure);
    assert_eq!(made.manifest.artifacts.len(), 2);
    verify_snapshot(&made).unwrap();

    // A file added between the readings: nothing kept.
    let added = save.join("NEW.BIN");
    AFTER_COPY.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || fs::write(&added, b"new").unwrap()));
    });
    let before = kept(&root);
    assert!(matches!(
        snapshot(
            StateEmulator::RetroArch,
            &save,
            &root,
            EmulatorQuiescence::Unknown
        ),
        Err(SaveSnapshotError::SourceChanged(_))
    ));
    assert_eq!(kept(&root), before, "nothing new, no partial folder");

    // A file gone between the readings: nothing kept.
    let gone = save.join("sub/ICON0.PNG");
    AFTER_COPY.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || fs::remove_file(&gone).unwrap()));
    });
    assert!(matches!(
        snapshot(
            StateEmulator::RetroArch,
            &save,
            &root,
            EmulatorQuiescence::Unknown
        ),
        Err(SaveSnapshotError::SourceChanged(_))
    ));
    assert_eq!(kept(&root), before);
}

#[test]
fn a_save_that_changes_between_the_two_readings_leaves_nothing() {
    let _drive = Drive::unwatchable(true);
    let dir = tempdir().unwrap();
    let save = dir.path().join("Game.srm");
    fs::write(&save, b"battery").unwrap();
    let root = dir.path().join("snapshots");

    // Changed after the first reading, before the copy: the copy no longer
    // matches what was read first.
    let early = save.clone();
    BETWEEN_READS.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || fs::write(&early, b"halfway").unwrap()));
    });
    assert!(matches!(
        snapshot(
            StateEmulator::RetroArch,
            &save,
            &root,
            EmulatorQuiescence::Unknown
        ),
        Err(SaveSnapshotError::SourceChanged(_))
    ));
    assert!(kept(&root).is_empty());
    BETWEEN_READS.with(|hook| *hook.borrow_mut() = None);

    // Changed after the copy, before the second reading, with the same size.
    let late = save.clone();
    AFTER_COPY.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || fs::write(&late, b"BATTERY").unwrap()));
    });
    assert!(matches!(
        snapshot(
            StateEmulator::RetroArch,
            &save,
            &root,
            EmulatorQuiescence::Unknown
        ),
        Err(SaveSnapshotError::SourceChanged(_))
    ));
    assert!(kept(&root).is_empty());
}

#[test]
fn a_running_emulator_or_a_save_in_use_is_still_refused() {
    let _drive = Drive::unwatchable(true);
    let dir = tempdir().unwrap();
    let save = dir.path().join("Game.srm");
    fs::write(&save, b"battery").unwrap();
    let root = dir.path().join("snapshots");
    assert!(matches!(
        snapshot(
            StateEmulator::RetroArch,
            &save,
            &root,
            EmulatorQuiescence::Running
        ),
        Err(SaveSnapshotError::EmulatorRunning)
    ));
    assert!(matches!(
        snapshot(
            StateEmulator::RetroArch,
            &save,
            &root,
            EmulatorQuiescence::CardInUse
        ),
        Err(SaveSnapshotError::CardInUse)
    ));
    assert!(kept(&root).is_empty());
}

#[test]
fn only_a_drive_emuwiz_cannot_watch_gets_the_marked_snapshot() {
    let dir = tempdir().unwrap();
    let save = dir.path().join("Game.srm");
    fs::write(&save, b"battery").unwrap();
    let root = dir.path().join("snapshots");
    {
        // Not known on an ordinary drive: refused as before.
        let _drive = Drive::unwatchable(false);
        assert!(matches!(
            snapshot(
                StateEmulator::RetroArch,
                &save,
                &root,
                EmulatorQuiescence::Unknown
            ),
            Err(SaveSnapshotError::EmulatorUseUnknown)
        ));
    }
    {
        // An emulator whose closure EmuWiz never checks: refused as before.
        let _drive = Drive::unwatchable(true);
        assert!(matches!(
            snapshot(
                StateEmulator::Dolphin,
                &save,
                &root,
                EmulatorQuiescence::Unknown
            ),
            Err(SaveSnapshotError::EmulatorUseUnknown)
        ));
        // Closed for certain: an ordinary snapshot, not marked.
        let made = snapshot(
            StateEmulator::RetroArch,
            &save,
            &root,
            EmulatorQuiescence::Closed,
        )
        .unwrap();
        assert!(!made.manifest.made_while_unsure);
    }
}

#[test]
fn older_emuwiz_versions_read_both_kinds_of_manifest() {
    let _drive = Drive::unwatchable(true);
    let dir = tempdir().unwrap();
    let save = dir.path().join("Game.srm");
    fs::write(&save, b"battery").unwrap();
    let root = dir.path().join("snapshots");
    let marked = snapshot(
        StateEmulator::RetroArch,
        &save,
        &root,
        EmulatorQuiescence::Unknown,
    )
    .unwrap();
    let ordinary = snapshot(
        StateEmulator::RetroArch,
        &save,
        &root,
        EmulatorQuiescence::Closed,
    )
    .unwrap();

    /// The manifest as the previous EmuWiz version declares it.
    #[derive(serde::Deserialize)]
    #[allow(dead_code)]
    struct PreviousManifest {
        format_version: u32,
        snapshot_id: String,
        game_identity: Option<String>,
        platform: Option<String>,
        emulator: Option<String>,
        emulator_profile: Option<String>,
        original_save_path: PathBuf,
        artifact_type: SaveArtifactType,
        provenance: SaveProvenance,
        snapshot_unix_seconds: u64,
        source_size_bytes: u64,
        artifacts: Vec<SaveArtifact>,
        completeness: SaveSnapshotCompleteness,
    }
    for made in [&marked, &ordinary] {
        let text = fs::read_to_string(made.storage_path.join("manifest.json")).unwrap();
        let previous: PreviousManifest = serde_json::from_str(&text).unwrap();
        assert_eq!(previous.format_version, 1);
        assert_eq!(previous.completeness, SaveSnapshotCompleteness::Complete);
    }
    // An ordinary snapshot's manifest is exactly as before: no new key.
    let text = fs::read_to_string(ordinary.storage_path.join("manifest.json")).unwrap();
    assert!(!text.contains("made_while_unsure"));
    // A manifest written by an older version reads as not marked.
    let old: SaveSnapshotManifest = serde_json::from_str(&text).unwrap();
    assert!(!old.made_while_unsure);
}

#[test]
fn a_snapshot_removed_by_hand_leaves_the_others_listed_and_whole() {
    // The page sends players to the snapshot folder to remove checked
    // copies themselves: the rest must not be affected by that.
    let _drive = Drive::unwatchable(true);
    let dir = tempdir().unwrap();
    let save = dir.path().join("Game.srm");
    fs::write(&save, b"battery").unwrap();
    let root = dir.path().join("snapshots");
    let safe = snapshot(
        StateEmulator::RetroArch,
        &save,
        &root,
        EmulatorQuiescence::Closed,
    )
    .unwrap();
    let checked = snapshot(
        StateEmulator::RetroArch,
        &save,
        &root,
        EmulatorQuiescence::Unknown,
    )
    .unwrap();
    let half = snapshot(
        StateEmulator::RetroArch,
        &save,
        &root,
        EmulatorQuiescence::Unknown,
    )
    .unwrap();

    // One removed whole, one only partly (its files folder).
    fs::remove_dir_all(&checked.storage_path).unwrap();
    fs::remove_dir_all(half.storage_path.join("files")).unwrap();

    let listed = list_snapshots_and_checked_copies(&root);
    let ids: Vec<&str> = listed
        .snapshots
        .iter()
        .map(|s| s.manifest.snapshot_id.as_str())
        .collect();
    assert!(ids.contains(&safe.manifest.snapshot_id.as_str()), "{ids:?}");
    assert!(
        !ids.contains(&checked.manifest.snapshot_id.as_str()),
        "{ids:?}"
    );
    for listed in &listed.snapshots {
        if listed.manifest.snapshot_id == safe.manifest.snapshot_id {
            verify_snapshot(listed).unwrap();
        }
        if listed.manifest.snapshot_id == half.manifest.snapshot_id {
            // Still listed from its manifest, but it can no longer be used.
            assert!(verify_snapshot(listed).is_err());
        }
    }
    // The save itself is untouched.
    assert_eq!(fs::read(&save).unwrap(), b"battery");
}

#[test]
fn the_listing_every_earlier_version_uses_never_shows_a_checked_copy() {
    // list_snapshots is unchanged since dev.10.4 (8874c8e7): what it lists
    // over the snapshot folder is what an older EmuWiz, after a rollback,
    // and every automatic step (Play with cheats, kept saves) would see.
    let _drive = Drive::unwatchable(true);
    let dir = tempdir().unwrap();
    let save = dir.path().join("Game.srm");
    fs::write(&save, b"battery").unwrap();
    let root = dir.path().join("snapshots");
    let safe = snapshot(
        StateEmulator::RetroArch,
        &save,
        &root,
        EmulatorQuiescence::Closed,
    )
    .unwrap();
    let checked = snapshot(
        StateEmulator::RetroArch,
        &save,
        &root,
        EmulatorQuiescence::Unknown,
    )
    .unwrap();
    let old = list_snapshots(&root);
    assert_eq!(old.snapshots, vec![safe.clone()]);
    assert!(old.warnings.is_empty(), "{:?}", old.warnings);
    assert!(!checked.storage_path.starts_with(&root));
    let pages = list_snapshots_and_checked_copies(&root);
    assert_eq!(pages.snapshots.len(), 2);
}

#[test]
fn a_snapshot_is_listed_only_from_its_own_kind_of_store() {
    let _drive = Drive::unwatchable(true);
    let dir = tempdir().unwrap();
    let save = dir.path().join("Game.srm");
    fs::write(&save, b"battery").unwrap();
    let root = dir.path().join("snapshots");
    let checked_root = checked_copy_root_beside(&root);
    let safe = snapshot(
        StateEmulator::RetroArch,
        &save,
        &root,
        EmulatorQuiescence::Closed,
    )
    .unwrap();
    let checked = snapshot(
        StateEmulator::RetroArch,
        &save,
        &root,
        EmulatorQuiescence::Unknown,
    )
    .unwrap();

    // Each copied by hand into the other store.
    let copy_tree = |from: &Path, to: &Path| {
        fs::create_dir_all(to.join("files")).unwrap();
        fs::copy(from.join("manifest.json"), to.join("manifest.json")).unwrap();
        for entry in fs::read_dir(from.join("files")).unwrap() {
            let entry = entry.unwrap();
            fs::copy(entry.path(), to.join("files").join(entry.file_name())).unwrap();
        }
    };
    copy_tree(
        &checked.storage_path,
        &root.join("game").join(&checked.manifest.snapshot_id),
    );
    copy_tree(
        &safe.storage_path,
        &checked_root.join("game").join(&safe.manifest.snapshot_id),
    );

    let pages = list_snapshots_and_checked_copies(&root);
    let kinds: Vec<(PathBuf, bool)> = pages
        .snapshots
        .iter()
        .map(|s| (s.storage_path.clone(), s.manifest.made_while_unsure))
        .collect();
    // Exactly the two originals, each from its own store; neither stray.
    assert_eq!(kinds.len(), 2, "{kinds:?}");
    assert!(
        kinds.contains(&(safe.storage_path.clone(), false)),
        "{kinds:?}"
    );
    assert!(
        kinds.contains(&(checked.storage_path.clone(), true)),
        "{kinds:?}"
    );
}

#[test]
fn a_checked_copy_store_that_cannot_be_made_says_why_and_leaves_nothing() {
    let _drive = Drive::unwatchable(true);
    let dir = tempdir().unwrap();
    let save = dir.path().join("Game.srm");
    fs::write(&save, b"battery").unwrap();
    let root = dir.path().join("snapshots");
    // Something that is not a folder where the store would be.
    fs::write(checked_copy_root_beside(&root), b"not a folder").unwrap();
    let error = snapshot(
        StateEmulator::RetroArch,
        &save,
        &root,
        EmulatorQuiescence::Unknown,
    )
    .expect_err("no store, no checked copy");
    assert!(
        error.to_string().contains("save-checked-copies"),
        "the reason names the folder: {error}"
    );
    assert_eq!(
        fs::read(checked_copy_root_beside(&root)).unwrap(),
        b"not a folder"
    );
    assert!(
        !root.exists(),
        "nothing written in the snapshot folder either"
    );
    assert_eq!(fs::read(&save).unwrap(), b"battery");
}

#[test]
fn a_save_that_cannot_be_read_says_why() {
    let _drive = Drive::unwatchable(true);
    let dir = tempdir().unwrap();
    let save = dir.path().join("SAVEDATA");
    fs::create_dir_all(&save).unwrap();
    // A link inside a save is never followed.
    std::os::unix::fs::symlink("/etc/hostname", save.join("LINK")).unwrap();
    let root = dir.path().join("snapshots");
    let error = snapshot(
        StateEmulator::RetroArch,
        &save,
        &root,
        EmulatorQuiescence::Unknown,
    )
    .expect_err("refused");
    assert!(
        !matches!(error, SaveSnapshotError::SourceChanged(_)),
        "{error}"
    );
    assert!(error.to_string().contains("could not be read"), "{error}");
    assert!(kept(&root).is_empty());
}

#[test]
fn every_other_snapshot_still_refuses_when_emuwiz_cannot_tell() {
    // Only the Create snapshot button keeps a checked copy (reviewer A, B1):
    // the shared create_snapshot_observed every automatic step uses is
    // exactly as in dev.10.4.
    let _drive = Drive::unwatchable(true);
    let dir = tempdir().unwrap();
    let save = dir.path().join("Game.srm");
    fs::write(&save, b"battery").unwrap();
    let root = dir.path().join("snapshots");
    assert!(matches!(
        create_snapshot_observed(
            StateEmulator::RetroArch,
            request(&save, &root, SaveArtifactType::Other),
            &Scan(EmulatorQuiescence::Unknown),
        ),
        Err(SaveSnapshotError::EmulatorUseUnknown)
    ));
    assert!(kept(&root).is_empty());
}
