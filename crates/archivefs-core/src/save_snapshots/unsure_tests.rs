//! Snapshots of a save on a drive where EmuWiz cannot tell whether the game
//! is open (owner 2026-12-22). These pretend the drive is such a drive and
//! turn kernel leases off for the test's thread, so they mean the same on
//! every runner.
use super::history::{create_snapshot_observed, list_snapshots};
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
    create_snapshot_observed(emulator, request(save, root, artifact_type), &Scan(scan))
}

/// Everything kept under the snapshot store, partial folders included.
fn kept(root: &Path) -> Vec<PathBuf> {
    let game = root.join("game");
    let Ok(entries) = fs::read_dir(&game) else {
        return Vec::new();
    };
    entries.map(|entry| entry.unwrap().path()).collect()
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
    // The mark is in the stored manifest, so the list shows it later.
    let listed = list_snapshots(&root);
    assert_eq!(listed.snapshots.len(), 1);
    assert!(listed.snapshots[0].manifest.made_while_unsure);
    // Only read: the save is unchanged.
    assert_eq!(fs::read(&save).unwrap(), b"battery");
    // Kept like any snapshot the person made: never automatic, never pruned.
    assert!(!destination::is_automatic(&listed.snapshots[0]));
    assert_eq!(
        destination::prune(&root, listed.snapshots.clone(), 1, None),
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

    let listed = list_snapshots(&root);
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
