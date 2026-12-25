use super::*;
use std::os::unix::fs::{MetadataExt, symlink};
use tempfile::tempdir;

struct Room(u64);
impl RestoreSpaceProvider for Room {
    fn available_bytes(&self, _: &Path) -> io::Result<u64> {
        Ok(self.0)
    }
}

const PLENTY: Room = Room(u64::MAX / 2);

fn write(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

/// A made-up PPSSPP profile: settings, one game save, one state.
fn ppsspp_profile(root: &Path) {
    write(
        &root.join("PSP/SYSTEM/ppsspp.ini"),
        b"[General]\nLanguage = en_US\n",
    );
    write(
        &root.join("PSP/SYSTEM/controls.ini"),
        b"[ControlMapping]\nUp = 1-19\n",
    );
    write(
        &root.join("PSP/SAVEDATA/ULUS00000/DATA.BIN"),
        b"made-up save 1",
    );
    write(
        &root.join("PSP/SAVEDATA/ULUS00000/PARAM.SFO"),
        b"made-up sfo",
    );
    write(
        &root.join("PSP/PPSSPP_STATE/ULUS00000_1.00_0.ppst"),
        b"made-up state",
    );
    // Installed game data: never part of the backup.
    write(&root.join("PSP/GAME/HOMEBREW/EBOOT.PBP"), b"made-up game");
}

fn request(emulator: StateEmulator, root: &Path, store: &Path) -> EmulatorBackupRequest {
    EmulatorBackupRequest {
        emulator,
        profile_root: root.to_path_buf(),
        storage_root: store.to_path_buf(),
        emulator_use: EmulatorUseStatus::NotDetected,
        now_unix_seconds: Some(1_000),
        for_version: Some("made-up 2.0".into()),
    }
}

fn every_mode(root: &Path, out: &mut Vec<(PathBuf, u32, bool)>) {
    for entry in fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        let meta = fs::symlink_metadata(&path).unwrap();
        out.push((path.clone(), meta.mode() & 0o777, meta.is_dir()));
        if meta.is_dir() {
            every_mode(&path, out);
        }
    }
}

#[test]
fn settings_and_saves_go_back_byte_for_byte_and_what_was_there_is_kept_first() {
    let profile = tempdir().unwrap();
    let store = tempdir().unwrap();
    let root = profile.path().join("ppsspp");
    ppsspp_profile(&root);
    let backup = back_up_emulator_for_shared(&request(StateEmulator::Ppsspp, &root, store.path()))
        .expect("backup");
    assert!(!backup.nothing_yet());
    assert_eq!(backup.for_version.as_deref(), Some("made-up 2.0"));
    // The sign-in file did not exist: recorded as not there, not as missing.
    assert!(backup.places.iter().any(|p| !p.existed));
    assert_eq!(
        backup.files(),
        5,
        "two settings, two save files and one state, no game: {backup:?}"
    );
    // Only the user's: folders 0700, files 0600.
    let mut modes = Vec::new();
    every_mode(store.path(), &mut modes);
    for (path, mode, dir) in &modes {
        assert_eq!(
            *mode,
            if *dir { 0o700 } else { 0o600 },
            "{}",
            path.display()
        );
    }
    // The person plays on with the second version: a newer save, a new save,
    // changed settings.
    write(
        &root.join("PSP/SAVEDATA/ULUS00000/DATA.BIN"),
        b"newer progress",
    );
    write(&root.join("PSP/SAVEDATA/ULUS11111/DATA.BIN"), b"only now");
    write(
        &root.join("PSP/SYSTEM/ppsspp.ini"),
        b"[General]\nLanguage = de_DE\n",
    );
    let restore = restore_emulator_backup(&backup, store.path(), EmulatorUseStatus::NotDetected)
        .expect("restore");
    assert_eq!(
        fs::read(root.join("PSP/SAVEDATA/ULUS00000/DATA.BIN")).unwrap(),
        b"made-up save 1"
    );
    assert_eq!(
        fs::read(root.join("PSP/SYSTEM/ppsspp.ini")).unwrap(),
        b"[General]\nLanguage = en_US\n"
    );
    assert!(!root.join("PSP/SAVEDATA/ULUS11111").exists());
    assert_eq!(
        fs::read(root.join("PSP/GAME/HOMEBREW/EBOOT.PBP")).unwrap(),
        b"made-up game"
    );
    // The newer and the new save are in the "before restore" backup...
    assert_eq!(restore.before.purpose, BackupPurpose::BeforeRestore);
    assert_eq!(list_emulator_backups(store.path()).len(), 2);
    // ...and that restore has its own way back.
    restore_emulator_backup(
        &restore.before,
        store.path(),
        EmulatorUseStatus::NotDetected,
    )
    .expect("restore the restore");
    assert_eq!(
        fs::read(root.join("PSP/SAVEDATA/ULUS00000/DATA.BIN")).unwrap(),
        b"newer progress"
    );
    assert_eq!(
        fs::read(root.join("PSP/SAVEDATA/ULUS11111/DATA.BIN")).unwrap(),
        b"only now"
    );
    assert_eq!(
        fs::read(root.join("PSP/SYSTEM/ppsspp.ini")).unwrap(),
        b"[General]\nLanguage = de_DE\n"
    );
}

#[test]
fn a_file_changing_during_the_copy_fails_the_backup_and_leaves_nothing() {
    let profile = tempdir().unwrap();
    let store = tempdir().unwrap();
    let root = profile.path().join("ppsspp");
    ppsspp_profile(&root);
    let changing = root.join("PSP/SAVEDATA/ULUS00000/DATA.BIN");
    let result = back_up(
        &request(StateEmulator::Ppsspp, &root, store.path()),
        BackupPurpose::BeforeSharedVersion,
        &PLENTY,
        &mut |index| {
            // After the first place is copied, the game writes its save.
            if index == 0 {
                fs::write(&changing, b"written meanwhile, longer").unwrap();
            }
        },
    );
    assert!(
        matches!(&result, Err(EmulatorBackupError::CopyFailed(why)) if why.contains("changed")),
        "{result:?}"
    );
    assert!(list_emulator_backups(store.path()).is_empty());
    let mut left = Vec::new();
    every_mode(store.path(), &mut left);
    assert!(
        left.iter()
            .all(|(path, _, dir)| *dir && !path.to_string_lossy().contains("place-")),
        "nothing that looks like a backup remains: {left:?}"
    );
}

#[test]
fn not_enough_space_is_refused_before_anything_is_copied() {
    let profile = tempdir().unwrap();
    let store = tempdir().unwrap();
    let root = profile.path().join("ppsspp");
    ppsspp_profile(&root);
    let result = back_up(
        &request(StateEmulator::Ppsspp, &root, store.path()),
        BackupPurpose::BeforeSharedVersion,
        &Room(10),
        &mut |_| {},
    );
    assert!(
        matches!(result, Err(EmulatorBackupError::InsufficientSpace { .. })),
        "{result:?}"
    );
    assert_eq!(fs::read_dir(store.path()).unwrap().count(), 0);
}

#[test]
fn an_open_or_maybe_open_emulator_is_refused_for_backup_and_restore() {
    let profile = tempdir().unwrap();
    let store = tempdir().unwrap();
    let root = profile.path().join("ppsspp");
    ppsspp_profile(&root);
    let mut running = request(StateEmulator::Ppsspp, &root, store.path());
    running.emulator_use = EmulatorUseStatus::Running;
    assert_eq!(
        back_up_emulator_for_shared(&running),
        Err(EmulatorBackupError::EmulatorRunning)
    );
    running.emulator_use = EmulatorUseStatus::Unknown;
    assert_eq!(
        back_up_emulator_for_shared(&running),
        Err(EmulatorBackupError::EmulatorUseUnknown)
    );
    assert_eq!(fs::read_dir(store.path()).unwrap().count(), 0);
    let backup =
        back_up_emulator_for_shared(&request(StateEmulator::Ppsspp, &root, store.path())).unwrap();
    for status in [EmulatorUseStatus::Running, EmulatorUseStatus::Unknown] {
        assert!(restore_emulator_backup(&backup, store.path(), status).is_err());
    }
    assert_eq!(
        list_emulator_backups(store.path()).len(),
        1,
        "no before-restore backup made"
    );
}

#[test]
fn a_link_out_of_the_profile_is_never_followed() {
    let profile = tempdir().unwrap();
    let elsewhere = tempdir().unwrap();
    let store = tempdir().unwrap();
    let root = profile.path().join("ppsspp");
    ppsspp_profile(&root);
    // A save folder that is a link to somewhere else.
    fs::remove_dir_all(root.join("PSP/SAVEDATA")).unwrap();
    write(&elsewhere.path().join("ULUS00000/DATA.BIN"), b"elsewhere");
    symlink(elsewhere.path(), root.join("PSP/SAVEDATA")).unwrap();
    assert!(matches!(
        emulator_places(StateEmulator::Ppsspp, &root),
        EmulatorPlaces::NotKnown(_)
    ));
    // A link inside a save folder.
    fs::remove_file(root.join("PSP/SAVEDATA")).unwrap();
    write(&root.join("PSP/SAVEDATA/ULUS00000/DATA.BIN"), b"here");
    symlink(
        elsewhere.path().join("ULUS00000/DATA.BIN"),
        root.join("PSP/SAVEDATA/ULUS00000/LINK.BIN"),
    )
    .unwrap();
    let result = back_up_emulator_for_shared(&request(StateEmulator::Ppsspp, &root, store.path()));
    assert!(
        matches!(result, Err(EmulatorBackupError::CopyFailed(_))),
        "{result:?}"
    );
    assert!(list_emulator_backups(store.path()).is_empty());
    // Never named in the message.
    assert!(!result.unwrap_err().to_string().contains("LINK.BIN"));
}

#[test]
fn a_never_opened_emulator_is_nothing_yet_not_unknown() {
    let profile = tempdir().unwrap();
    let store = tempdir().unwrap();
    let root = profile.path().join("ppsspp");
    fs::create_dir_all(&root).unwrap();
    assert!(matches!(
        emulator_places(StateEmulator::Ppsspp, &root),
        EmulatorPlaces::Known(_)
    ));
    let backup =
        back_up_emulator_for_shared(&request(StateEmulator::Ppsspp, &root, store.path())).unwrap();
    assert!(backup.nothing_yet());
    assert_eq!(list_emulator_backups(store.path()).len(), 1);
}

#[test]
fn cemu_takes_only_saves_of_the_data_folder_its_settings_name() {
    let base = tempdir().unwrap();
    let root = base.path().join("Cemu");
    let data_home = base.path().join("share");
    let moved = base.path().join("my-mlc");
    fs::create_dir_all(moved.join("usr/save")).unwrap();
    fs::create_dir_all(moved.join("usr/title")).unwrap();
    write(
        &root.join("settings.xml"),
        format!(
            "<content><mlc_path>{}</mlc_path></content>",
            moved.display()
        )
        .as_bytes(),
    );
    let EmulatorPlaces::Known(places) = places_with(StateEmulator::Cemu, &root, Some(&data_home))
    else {
        panic!("known");
    };
    let saves: Vec<&EmulatorPlace> = places
        .iter()
        .filter(|p| p.kind == PlaceKind::Saves)
        .collect();
    assert_eq!(saves.len(), 1);
    assert_eq!(
        saves[0].path,
        moved.join("usr/save"),
        "never usr/title, never the default"
    );
    // Set to a folder that is not there: not known, not the empty default.
    write(
        &root.join("settings.xml"),
        b"<content><mlc_path>/nowhere/mlc</mlc_path></content>",
    );
    assert!(matches!(
        places_with(StateEmulator::Cemu, &root, Some(&data_home)),
        EmulatorPlaces::NotKnown(_)
    ));
    // Not set, used, and no data folder anywhere: not known.
    write(&root.join("settings.xml"), b"<content></content>");
    assert!(matches!(
        places_with(StateEmulator::Cemu, &root, Some(&data_home)),
        EmulatorPlaces::NotKnown(_)
    ));
    // Not set: the default data folder.
    fs::create_dir_all(data_home.join("Cemu/mlc01/usr/save")).unwrap();
    let EmulatorPlaces::Known(places) = places_with(StateEmulator::Cemu, &root, Some(&data_home))
    else {
        panic!("known");
    };
    assert!(
        places
            .iter()
            .any(|p| p.path == data_home.join("Cemu/mlc01/usr/save"))
    );
}

#[test]
fn an_emulator_without_a_known_layout_is_not_known() {
    let base = tempdir().unwrap();
    for emulator in [
        StateEmulator::Xemu,
        StateEmulator::Flycast,
        StateEmulator::Snes9x,
    ] {
        assert!(matches!(
            emulator_places(emulator, base.path()),
            EmulatorPlaces::NotKnown(_)
        ));
    }
    // A moved PCSX2 memory card folder.
    write(
        &base.path().join("inis/PCSX2.ini"),
        b"[Folders]\nMemoryCards = /media/cards\n",
    );
    assert!(matches!(
        emulator_places(StateEmulator::Pcsx2, base.path()),
        EmulatorPlaces::NotKnown(_)
    ));
}

#[test]
fn a_restore_that_fails_part_way_leaves_every_place_as_it_was() {
    let profile = tempdir().unwrap();
    let store = tempdir().unwrap();
    let root = profile.path().join("ppsspp");
    ppsspp_profile(&root);
    let backup =
        back_up_emulator_for_shared(&request(StateEmulator::Ppsspp, &root, store.path())).unwrap();
    write(
        &root.join("PSP/SAVEDATA/ULUS00000/DATA.BIN"),
        b"newer progress",
    );
    let result = restore_with(
        &backup,
        store.path(),
        EmulatorUseStatus::NotDetected,
        &PLENTY,
        &mut |index| {
            if index == 3 {
                Err("made-up failure".into())
            } else {
                Ok(())
            }
        },
    );
    assert!(
        matches!(result, Err(EmulatorBackupError::RestoreFailed(_))),
        "{result:?}"
    );
    assert_eq!(
        fs::read(root.join("PSP/SAVEDATA/ULUS00000/DATA.BIN")).unwrap(),
        b"newer progress"
    );
    let leftovers: Vec<_> = fs::read_dir(root.join("PSP"))
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains(".emuwiz-"))
        .collect();
    assert!(leftovers.is_empty(), "no staging left beside the places");
}
