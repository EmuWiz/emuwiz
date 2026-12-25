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

fn read(path: &Path) -> Vec<u8> {
    fs::read(path).unwrap()
}

fn set_time(path: &Path, seconds: u64) {
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(UNIX_EPOCH + Duration::from_secs(seconds))
        .unwrap();
}

const SAVE: &str = "PSP/SAVEDATA/ULUS00000/DATA.BIN";
const INI: &str = "PSP/SYSTEM/ppsspp.ini";

/// A made-up PPSSPP folder: settings, one game save, one state, all dated
/// well before "now".
fn ppsspp_profile(root: &Path) {
    write(&root.join(INI), b"[General]\nLanguage = en_US\n");
    write(
        &root.join("PSP/SYSTEM/controls.ini"),
        b"[ControlMapping]\nUp = 1-19\n",
    );
    write(&root.join(SAVE), b"made-up save 1");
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
    for file in [
        INI,
        "PSP/SYSTEM/controls.ini",
        SAVE,
        "PSP/SAVEDATA/ULUS00000/PARAM.SFO",
        "PSP/PPSSPP_STATE/ULUS00000_1.00_0.ppst",
    ] {
        set_time(&root.join(file), 1_500_000_000);
    }
}

fn request(emulator: StateEmulator, root: &Path, store: &Path) -> EmulatorBackupRequest {
    EmulatorBackupRequest {
        emulator,
        profile_root: root.to_path_buf(),
        storage_root: store.to_path_buf(),
        emulator_use: EmulatorUseStatus::NotDetected,
        now_unix_seconds: None,
        for_version: Some("made-up 2.0".into()),
    }
}

fn backup_of(root: &Path, store: &Path) -> EmulatorBackup {
    back_up_emulator_for_shared(&request(StateEmulator::Ppsspp, root, store)).expect("backup")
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

fn hidden_neighbours(folder: &Path) -> Vec<String> {
    fs::read_dir(folder)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains(".emuwiz-"))
        .collect()
}

/// The person plays on with the second version: newer progress, a new
/// save, changed settings.
fn play_on(root: &Path) {
    write(&root.join(SAVE), b"newer progress");
    write(&root.join("PSP/SAVEDATA/ULUS11111/DATA.BIN"), b"only now");
    write(&root.join(INI), b"[General]\nLanguage = de_DE\n");
}

/// The saves press, carrying the number of newer files the card showed.
fn saves_press(backup: &EmulatorBackup) -> RestoreScope {
    RestoreScope::SavesOnly {
        newer_files_said: newer_save_files(backup).unwrap(),
    }
}

fn stop_at(step: Step) -> impl FnMut(Step) -> Result<(), String> {
    move |now| {
        if now == step {
            panic!("made-up stop");
        }
        Ok(())
    }
}

#[test]
fn settings_and_saves_go_back_byte_for_byte_with_their_times_and_the_restore_has_a_way_back() {
    let profile = tempdir().unwrap();
    let store = tempdir().unwrap();
    let root = profile.path().join("ppsspp");
    ppsspp_profile(&root);
    let backup = backup_of(&root, store.path());
    assert!(!backup.nothing_yet());
    assert_eq!(backup.for_version.as_deref(), Some("made-up 2.0"));
    // The sign-in file did not exist: recorded as not there, not as missing.
    assert!(backup.places.iter().any(|p| !p.existed));
    assert_eq!(
        backup.files(),
        5,
        "settings, saves and state, no game: {backup:?}"
    );
    // Only the user's: folders 0700, files 0600 (the lock file too).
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
    play_on(&root);
    // Two presses: settings, then saves.
    restore_emulator_backup(
        &backup,
        store.path(),
        EmulatorUseStatus::NotDetected,
        RestoreScope::SettingsOnly,
    )
    .expect("settings");
    let restore = restore_emulator_backup(
        &backup,
        store.path(),
        EmulatorUseStatus::NotDetected,
        saves_press(&backup),
    )
    .expect("saves");
    assert_eq!(read(&root.join(SAVE)), b"made-up save 1");
    assert_eq!(read(&root.join(INI)), b"[General]\nLanguage = en_US\n");
    assert!(!root.join("PSP/SAVEDATA/ULUS11111").exists());
    assert_eq!(
        read(&root.join("PSP/GAME/HOMEBREW/EBOOT.PBP")),
        b"made-up game"
    );
    // Original times, not today's.
    for file in [INI, SAVE] {
        assert_eq!(
            fs::metadata(root.join(file)).unwrap().modified().unwrap(),
            UNIX_EPOCH + Duration::from_secs(1_500_000_000),
            "{file}"
        );
    }
    assert!(hidden_neighbours(&root.join("PSP")).is_empty());
    assert!(hidden_neighbours(&root.join("PSP/SYSTEM")).is_empty());
    // The newer and the new save are in the "before restore" backup...
    assert_eq!(restore.before.purpose, BackupPurpose::BeforeRestore);
    assert!(
        restore
            .before
            .places
            .iter()
            .all(|place| place.place.kind == PlaceKind::Saves)
    );
    assert_eq!(list_emulator_backups(store.path()).len(), 3);
    // History may name save files, never settings files.
    for place in &backup.places {
        assert_eq!(
            backup.file_names_may_be_shown(place),
            place.place.kind == PlaceKind::Saves
        );
    }
    // ...and that restore has its own way back, which never touches settings.
    restore_emulator_backup(
        &restore.before,
        store.path(),
        EmulatorUseStatus::NotDetected,
        saves_press(&restore.before),
    )
    .expect("restore the restore");
    assert_eq!(read(&root.join(SAVE)), b"newer progress");
    assert_eq!(
        read(&root.join("PSP/SAVEDATA/ULUS11111/DATA.BIN")),
        b"only now"
    );
    assert_eq!(read(&root.join(INI)), b"[General]\nLanguage = en_US\n");
}

#[test]
fn settings_only_leaves_every_save_alone_and_newer_saves_are_counted_first() {
    let profile = tempdir().unwrap();
    let store = tempdir().unwrap();
    let root = profile.path().join("ppsspp");
    ppsspp_profile(&root);
    let backup = backup_of(&root, store.path());
    play_on(&root);
    // Dated after the backup: one newer save, one that exists only now.
    let later = backup.made_unix_seconds + 100;
    set_time(&root.join(SAVE), later);
    set_time(&root.join("PSP/SAVEDATA/ULUS11111/DATA.BIN"), later);
    assert_eq!(newer_save_files(&backup).unwrap(), 2);
    let restore = restore_emulator_backup(
        &backup,
        store.path(),
        EmulatorUseStatus::NotDetected,
        RestoreScope::SettingsOnly,
    )
    .expect("settings only");
    assert_eq!(read(&root.join(INI)), b"[General]\nLanguage = en_US\n");
    assert_eq!(read(&root.join(SAVE)), b"newer progress");
    assert_eq!(
        read(&root.join("PSP/SAVEDATA/ULUS11111/DATA.BIN")),
        b"only now"
    );
    // The backup made just before holds only the folders it replaced.
    assert!(
        restore
            .before
            .places
            .iter()
            .all(|place| place.place.kind == PlaceKind::Settings)
    );
}

#[test]
fn a_file_changing_during_the_copy_fails_the_backup_and_leaves_nothing() {
    let profile = tempdir().unwrap();
    let store = tempdir().unwrap();
    let root = profile.path().join("ppsspp");
    ppsspp_profile(&root);
    let changing = root.join(SAVE);
    let result = back_up(
        &request(StateEmulator::Ppsspp, &root, store.path()),
        BackupPurpose::BeforeSharedVersion,
        &PLENTY,
        &mut |index| {
            // After the first folder is copied, the game writes its save.
            if index == 0 {
                fs::write(&changing, b"written meanwhile, longer").unwrap();
            }
        },
    );
    let Err(EmulatorBackupError::CopyFailed(why)) = &result else {
        panic!("{result:?}");
    };
    assert!(
        why.contains("changed") && why.contains("No backup was kept"),
        "{why}"
    );
    assert!(list_emulator_backups(store.path()).is_empty());
    let mut left = Vec::new();
    every_mode(store.path(), &mut left);
    assert!(
        left.iter()
            .all(|(path, _, dir)| !path.to_string_lossy().contains("place-")
                && (*dir || path.ends_with(LOCK_FILE))),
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
    assert!(list_emulator_backups(store.path()).is_empty());
    let mut left = Vec::new();
    every_mode(store.path(), &mut left);
    assert!(
        left.iter()
            .all(|(path, _, dir)| *dir || path.ends_with(LOCK_FILE)),
        "{left:?}"
    );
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
    let backup = backup_of(&root, store.path());
    for status in [EmulatorUseStatus::Running, EmulatorUseStatus::Unknown] {
        assert!(
            restore_emulator_backup(&backup, store.path(), status, saves_press(&backup)).is_err()
        );
    }
    assert_eq!(
        list_emulator_backups(store.path()).len(),
        1,
        "no before-restore backup made"
    );
}

#[test]
fn a_second_backup_or_restore_of_the_same_emulator_waits_its_turn() {
    let profile = tempdir().unwrap();
    let store = tempdir().unwrap();
    let root = profile.path().join("ppsspp");
    ppsspp_profile(&root);
    let backup = backup_of(&root, store.path());
    let held = lock_emulator(store.path(), StateEmulator::Ppsspp).unwrap();
    assert_eq!(
        back_up_emulator_for_shared(&request(StateEmulator::Ppsspp, &root, store.path())),
        Err(EmulatorBackupError::Busy)
    );
    assert_eq!(
        restore_emulator_backup(
            &backup,
            store.path(),
            EmulatorUseStatus::NotDetected,
            RestoreScope::SettingsOnly
        ),
        Err(EmulatorBackupError::Busy)
    );
    drop(held);
    assert!(
        back_up_emulator_for_shared(&request(StateEmulator::Ppsspp, &root, store.path())).is_ok()
    );
}

#[test]
fn a_file_written_after_the_before_backup_survives_and_the_restore_is_refused() {
    let profile = tempdir().unwrap();
    let store = tempdir().unwrap();
    let root = profile.path().join("ppsspp");
    ppsspp_profile(&root);
    let backup = backup_of(&root, store.path());
    play_on(&root);
    // The saves press swaps SAVEDATA (0) first, then PPSSPP_STATE (1).
    let late = root.join("PSP/PPSSPP_STATE/ULUS22222_1.00_0.ppst");
    let last = 1;
    let result = restore_with(
        &backup,
        store.path(),
        EmulatorUseStatus::NotDetected,
        saves_press(&backup),
        &PLENTY,
        &mut |step| {
            // Everything is prepared; the emulator saves just before the swap.
            if step == Step::Staged(last) {
                write(&late, b"saved during the restore");
            }
            Ok(())
        },
    );
    let Err(EmulatorBackupError::RestoreFailed(why)) = &result else {
        panic!("{result:?}");
    };
    assert!(
        why.contains("changed") && why.contains("each is back as it was"),
        "{why}"
    );
    assert_eq!(read(&late), b"saved during the restore");
    assert_eq!(read(&root.join(SAVE)), b"newer progress");
    assert_eq!(
        read(&root.join(INI)),
        b"[General]\nLanguage = de_DE\n",
        "settings put back too"
    );
    assert!(hidden_neighbours(&root.join("PSP")).is_empty());
    assert!(hidden_neighbours(&root.join("PSP/SYSTEM")).is_empty());
}

#[test]
fn a_restore_that_fails_part_way_says_only_what_it_checked() {
    let profile = tempdir().unwrap();
    let store = tempdir().unwrap();
    let root = profile.path().join("ppsspp");
    ppsspp_profile(&root);
    let backup = backup_of(&root, store.path());
    play_on(&root);
    let result = restore_with(
        &backup,
        store.path(),
        EmulatorUseStatus::NotDetected,
        saves_press(&backup),
        &PLENTY,
        &mut |step| match step {
            Step::SetAside(1) => Err("made-up failure".into()),
            _ => Ok(()),
        },
    );
    let Err(EmulatorBackupError::RestoreFailed(why)) = &result else {
        panic!("{result:?}");
    };
    assert!(why.contains("each is back as it was"), "{why}");
    assert_eq!(read(&root.join(SAVE)), b"newer progress");
    assert_eq!(read(&root.join(INI)), b"[General]\nLanguage = de_DE\n");
    assert!(hidden_neighbours(&root.join("PSP")).is_empty());
}

#[test]
fn a_restore_stopped_between_set_aside_and_swap_is_settled_next_time() {
    let profile = tempdir().unwrap();
    let store = tempdir().unwrap();
    let root = profile.path().join("ppsspp");
    ppsspp_profile(&root);
    let backup = backup_of(&root, store.path());
    play_on(&root);
    // EmuWiz is stopped right after the saves folder was set aside: no
    // roll-back runs (an unwinding panic stands in for the stop).
    let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        restore_with(
            &backup,
            store.path(),
            EmulatorUseStatus::NotDetected,
            saves_press(&backup),
            &PLENTY,
            &mut stop_at(Step::SetAside(0)),
        )
    }));
    assert!(stopped.is_err());
    assert!(
        !root.join("PSP/SAVEDATA").exists(),
        "the saves folder is missing now"
    );
    let report = recover_interrupted_restores(StateEmulator::Ppsspp, &root, store.path()).unwrap();
    assert_eq!(report.put_back, vec![PlaceKind::Saves]);
    assert!(report.kept_restored.is_empty(), "{report:?}");
    assert!(report.needs_attention.is_empty(), "{report:?}");
    assert!(report.removed_copies >= 1);
    assert!(report.message().is_some());
    assert_eq!(read(&root.join(SAVE)), b"newer progress");
    assert_eq!(
        read(&root.join("PSP/SAVEDATA/ULUS11111/DATA.BIN")),
        b"only now"
    );
    assert!(hidden_neighbours(&root.join("PSP")).is_empty());
    assert!(hidden_neighbours(&root.join("PSP/SYSTEM")).is_empty());
    // Settled: the next backup runs, and nothing is left to report.
    assert!(
        back_up_emulator_for_shared(&request(StateEmulator::Ppsspp, &root, store.path())).is_ok()
    );
    assert_eq!(
        recover_interrupted_restores(StateEmulator::Ppsspp, &root, store.path()).unwrap(),
        RecoveryReport::default()
    );
}

#[test]
fn a_hidden_folder_not_in_any_backup_blocks_until_the_person_sorts_it_out() {
    let profile = tempdir().unwrap();
    let store = tempdir().unwrap();
    let root = profile.path().join("ppsspp");
    ppsspp_profile(&root);
    let backup = backup_of(&root, store.path());
    let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        restore_with(
            &backup,
            store.path(),
            EmulatorUseStatus::NotDetected,
            saves_press(&backup),
            &PLENTY,
            &mut stop_at(Step::SetAside(0)),
        )
    }));
    assert!(stopped.is_err());
    // Meanwhile the emulator made a fresh saves folder, and the hidden one
    // was changed: it is no longer what the backup holds.
    write(&root.join("PSP/SAVEDATA/ULUS33333/DATA.BIN"), b"fresh");
    let aside = hidden_neighbours(&root.join("PSP"))
        .into_iter()
        .find(|name| name.contains("emuwiz-old"))
        .unwrap();
    write(
        &root.join("PSP").join(&aside).join("EXTRA.BIN"),
        b"only here",
    );
    let result = back_up_emulator_for_shared(&request(StateEmulator::Ppsspp, &root, store.path()));
    assert!(
        matches!(result, Err(EmulatorBackupError::NeedsAttention(_))),
        "{result:?}"
    );
    assert_eq!(
        read(&root.join("PSP").join(&aside).join("EXTRA.BIN")),
        b"only here"
    );
}

#[test]
fn a_half_made_backup_left_by_a_stop_is_removed_before_the_next_one() {
    let profile = tempdir().unwrap();
    let store = tempdir().unwrap();
    let root = profile.path().join("ppsspp");
    ppsspp_profile(&root);
    let half = store.path().join("PPSSPP/.1-2-3.partial/place-0");
    write(&half.join("copy/files/ppsspp.ini"), b"[General]\n");
    backup_of(&root, store.path());
    assert!(!store.path().join("PPSSPP/.1-2-3.partial").exists());
}

#[test]
fn a_shortcut_out_of_the_emulators_folder_is_never_followed() {
    let profile = tempdir().unwrap();
    let elsewhere = tempdir().unwrap();
    let store = tempdir().unwrap();
    let root = profile.path().join("ppsspp");
    ppsspp_profile(&root);
    // A saves folder that is a shortcut to somewhere else.
    fs::remove_dir_all(root.join("PSP/SAVEDATA")).unwrap();
    write(&elsewhere.path().join("ULUS00000/DATA.BIN"), b"elsewhere");
    symlink(elsewhere.path(), root.join("PSP/SAVEDATA")).unwrap();
    assert!(matches!(
        emulator_places(StateEmulator::Ppsspp, &root),
        EmulatorPlaces::NotKnown(_)
    ));
    // A shortcut inside a saves folder.
    fs::remove_file(root.join("PSP/SAVEDATA")).unwrap();
    write(&root.join(SAVE), b"here");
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
    let backup = backup_of(&root, store.path());
    assert!(backup.nothing_yet());
    assert_eq!(list_emulator_backups(store.path()).len(), 1);
}

fn cemu_saves(root: &Path, homes: &Homes) -> Option<PathBuf> {
    match places_with(StateEmulator::Cemu, root, homes) {
        EmulatorPlaces::Known(places) => places
            .into_iter()
            .find(|place| place.kind == PlaceKind::Saves)
            .map(|place| place.path),
        EmulatorPlaces::NotKnown(_) => None,
    }
}

#[test]
fn cemu_takes_only_saves_of_the_game_data_folder_its_settings_name() {
    let base = tempdir().unwrap();
    let root = base.path().join("Cemu");
    let homes = Homes::default();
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
    assert_eq!(
        cemu_saves(&root, &homes),
        Some(moved.join("usr/save")),
        "never usr/title"
    );
    // Set to a folder that is not there: not known, not an empty default.
    write(
        &root.join("settings.xml"),
        b"<content><mlc_path>/nowhere/mlc</mlc_path></content>",
    );
    assert_eq!(cemu_saves(&root, &homes), None);
}

#[test]
fn cemu_settings_are_never_paired_with_another_installations_saves() {
    let base = tempdir().unwrap();
    let homes = Homes {
        config: Some(base.path().join("config")),
        data: Some(base.path().join("share")),
    };
    let ordinary_saves = base.path().join("share/Cemu/mlc01/usr/save");
    fs::create_dir_all(&ordinary_saves).unwrap();
    // The ordinary settings folder: the ordinary data folder.
    let ordinary = base.path().join("config/Cemu");
    write(&ordinary.join("settings.xml"), b"<content></content>");
    assert_eq!(cemu_saves(&ordinary, &homes), Some(ordinary_saves.clone()));
    // A Flatpak: its own data folder, even though the ordinary one exists.
    let app = base.path().join(".var/app/info.cemu.Cemu");
    let flatpak = app.join("config/Cemu");
    write(&flatpak.join("settings.xml"), b"<content></content>");
    fs::create_dir_all(app.join("data/Cemu/mlc01/usr/save")).unwrap();
    assert_eq!(
        cemu_saves(&flatpak, &homes),
        Some(app.join("data/Cemu/mlc01/usr/save"))
    );
    // Any other used Cemu folder without a data folder inside: not known.
    let other = base.path().join("Games/Cemu");
    write(&other.join("settings.xml"), b"<content></content>");
    assert_eq!(cemu_saves(&other, &homes), None);
    // ...with one inside: that one.
    fs::create_dir_all(other.join("mlc01/usr/save")).unwrap();
    assert_eq!(
        cemu_saves(&other, &homes),
        Some(other.join("mlc01/usr/save"))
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

/// Save Centre and the backup must not disagree: every save, card or state
/// Save Centre lists is inside a folder the backup takes as saves, and every
/// save the backup takes is shown by Save Centre.
#[test]
fn save_centre_and_the_backup_agree_on_where_the_saves_are() {
    use crate::persistent_state_inventory::{
        PersistentStateRoot, PersistentStateType, inventory_persistent_state,
    };
    let base = tempdir().unwrap();
    let cases: [(StateEmulator, &str, &[&str]); 5] = [
        (
            StateEmulator::Ppsspp,
            "ppsspp",
            &[
                INI,
                "PSP/SAVEDATA/ULUS00000/DATA.BIN",
                "PSP/SAVEDATA/ULUS00000/PARAM.SFO",
                "PSP/PPSSPP_STATE/ULUS00000_1.00_0.ppst",
            ],
        ),
        (
            StateEmulator::Pcsx2,
            "pcsx2",
            &[
                "inis/PCSX2.ini",
                "memcards/Mcd001.ps2",
                "sstates/SLUS-00000 (ABCD1234).00.p2s",
            ],
        ),
        (
            StateEmulator::DuckStation,
            "duckstation",
            &[
                "settings.ini",
                "memcards/shared_card_1.mcd",
                "savestates/SLUS-00000_1.sav",
            ],
        ),
        (
            StateEmulator::Rpcs3,
            "rpcs3",
            &[
                "config.yml",
                "dev_hdd0/home/00000001/savedata/BLUS00000/PARAM.SFO",
            ],
        ),
        (
            StateEmulator::Cemu,
            "cemu",
            &[
                "settings.xml",
                "mlc01/usr/save/00050000/10100000/user/80000001/save.dat",
            ],
        ),
    ];
    for (emulator, name, files) in cases {
        let root = base.path().join(name);
        for file in files {
            write(&root.join(file), b"made-up");
        }
        let EmulatorPlaces::Known(places) = places_with(emulator, &root, &Homes::default()) else {
            panic!("{name}: known");
        };
        let saves: Vec<&Path> = places
            .iter()
            .filter(|place| place.kind == PlaceKind::Saves)
            .map(|place| place.path.as_path())
            .collect();
        let inventory =
            inventory_persistent_state(&[PersistentStateRoot::configured(emulator, &root, None)]);
        for record in &inventory.records {
            if matches!(
                record.state_type,
                PersistentStateType::NativeSave
                    | PersistentStateType::MemoryCard
                    | PersistentStateType::SaveState
            ) {
                assert!(
                    saves.iter().any(|folder| record.path.starts_with(folder)),
                    "{name}: Save Centre lists a save the backup would not take: {:?}",
                    record.path.strip_prefix(&root)
                );
            }
        }
        // Save states are taken by the backup but not all are listed by
        // Save Centre from an emulator folder (PPSSPP_STATE is not): taking
        // more than is shown loses nothing, so only game saves and cards
        // must be shown.
        for file in files
            .iter()
            .filter(|file| {
                !["PPSSPP_STATE/", "sstates/", "savestates/"]
                    .iter()
                    .any(|states| file.contains(states))
            })
            .map(|file| root.join(file))
        {
            if saves.iter().any(|folder| file.starts_with(folder)) {
                assert!(
                    inventory
                        .records
                        .iter()
                        .any(|record| file.starts_with(&record.path)),
                    "{name}: a save the backup takes is not shown by Save Centre: {:?}",
                    file.strip_prefix(&root)
                );
            }
        }
    }
}

#[test]
fn utc_dates_are_plain() {
    assert_eq!(utc(0), "1970-01-01 00:00 UTC");
    assert_eq!(utc(1_500_000_000), "2017-07-14 02:40 UTC");
    assert_eq!(utc(951_782_400), "2000-02-29 00:00 UTC");
}

#[test]
fn a_restore_stopped_after_its_first_swap_is_undone_as_one_whole() {
    let profile = tempdir().unwrap();
    let store = tempdir().unwrap();
    let root = profile.path().join("ppsspp");
    ppsspp_profile(&root);
    let backup = backup_of(&root, store.path());
    play_on(&root);
    // SAVEDATA (0) already has the restored copy; PPSSPP_STATE (1) is set
    // aside when EmuWiz stops.
    let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        restore_with(
            &backup,
            store.path(),
            EmulatorUseStatus::NotDetected,
            saves_press(&backup),
            &PLENTY,
            &mut stop_at(Step::SetAside(1)),
        )
    }));
    assert!(stopped.is_err());
    let report = recover_interrupted_restores(StateEmulator::Ppsspp, &root, store.path()).unwrap();
    // Never half restored: both saves folders are back as they were before.
    assert_eq!(report.put_back, vec![PlaceKind::Saves], "{report:?}");
    assert!(report.kept_restored.is_empty(), "{report:?}");
    assert!(report.choices.is_empty() && report.needs_attention.is_empty());
    let message = report.message().unwrap();
    assert!(message.contains("nothing of it was restored"), "{message}");
    assert_eq!(read(&root.join(SAVE)), b"newer progress");
    assert_eq!(
        read(&root.join("PSP/SAVEDATA/ULUS11111/DATA.BIN")),
        b"only now"
    );
    assert!(hidden_neighbours(&root.join("PSP")).is_empty());
    assert_eq!(
        recover_interrupted_restores(StateEmulator::Ppsspp, &root, store.path()).unwrap(),
        RecoveryReport::default()
    );
}

#[test]
fn a_restore_stopped_after_every_folder_was_put_back_is_finished() {
    let profile = tempdir().unwrap();
    let store = tempdir().unwrap();
    let root = profile.path().join("ppsspp");
    ppsspp_profile(&root);
    let backup = backup_of(&root, store.path());
    play_on(&root);
    let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        restore_with(
            &backup,
            store.path(),
            EmulatorUseStatus::NotDetected,
            saves_press(&backup),
            &PLENTY,
            &mut stop_at(Step::Checked),
        )
    }));
    assert!(stopped.is_err());
    let report = recover_interrupted_restores(StateEmulator::Ppsspp, &root, store.path()).unwrap();
    assert_eq!(report.kept_restored, vec![PlaceKind::Saves], "{report:?}");
    assert!(report.put_back.is_empty(), "{report:?}");
    assert_eq!(read(&root.join(SAVE)), b"made-up save 1");
    assert!(!root.join("PSP/SAVEDATA/ULUS11111").exists());
    assert!(hidden_neighbours(&root.join("PSP")).is_empty());
}

/// Blocker (review of 01f99f95): a removal cut short must never be offered
/// as a folder from before the restore.
#[test]
fn a_removal_cut_short_is_finished_without_asking_and_never_offered() {
    let profile = tempdir().unwrap();
    let store = tempdir().unwrap();
    let root = profile.path().join("ppsspp");
    ppsspp_profile(&root);
    let backup = backup_of(&root, store.path());
    play_on(&root);
    let restore = restore_emulator_backup(
        &backup,
        store.path(),
        EmulatorUseStatus::NotDetected,
        saves_press(&backup),
    )
    .unwrap();
    assert_eq!(restore.note, None);
    // A removal stopped half-way: the folder already has its "gone" name.
    let half = root.join(format!(
        "PSP/.SAVEDATA.emuwiz-gone-{}-1-2",
        restore.before.backup_id
    ));
    write(&half.join("ULUS00000/DATA.BIN"), b"half removed");
    let report = recover_interrupted_restores(StateEmulator::Ppsspp, &root, store.path()).unwrap();
    assert!(report.choices.is_empty(), "{report:?}");
    assert!(report.removed_copies >= 1, "{report:?}");
    assert!(!half.exists());
    assert_eq!(read(&root.join(SAVE)), b"made-up save 1");
}

/// Blocker (review of 01f99f95): keeping the folder made since never moves
/// it; a stop during the copy of the other one leaves both where they were.
#[test]
fn a_choice_stopped_during_its_copy_leaves_the_folder_made_since_in_place() {
    let profile = tempdir().unwrap();
    let store = tempdir().unwrap();
    let root = profile.path().join("ppsspp");
    stopped_restore_then_a_new_folder(&root, store.path());
    let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        settle_choice_with(
            StateEmulator::Ppsspp,
            &root,
            store.path(),
            &root.join("PSP/SAVEDATA"),
            KeepFolder::MadeSince,
            EmulatorUseStatus::NotDetected,
            &mut |_| panic!("made-up stop during the copy"),
        )
    }));
    assert!(stopped.is_err());
    assert_eq!(
        read(&root.join("PSP/SAVEDATA/ULUS44444/DATA.BIN")),
        b"new since",
        "the folder in use is still the one made since"
    );
    let names = hidden_neighbours(&root.join("PSP"));
    assert!(
        names.iter().all(|name| name.contains("emuwiz-old")),
        "only the folder from before the restore is hidden: {names:?}"
    );
    let report = recover_interrupted_restores(StateEmulator::Ppsspp, &root, store.path()).unwrap();
    assert_eq!(report.choices.len(), 1, "{report:?}");
}

#[test]
fn a_saves_press_is_refused_when_the_newer_saves_shown_are_no_longer_true() {
    let profile = tempdir().unwrap();
    let store = tempdir().unwrap();
    let root = profile.path().join("ppsspp");
    ppsspp_profile(&root);
    let backup = backup_of(&root, store.path());
    let press = saves_press(&backup);
    write(
        &root.join("PSP/SAVEDATA/ULUS55555/DATA.BIN"),
        b"saved after the card",
    );
    let result =
        restore_emulator_backup(&backup, store.path(), EmulatorUseStatus::NotDetected, press);
    let Err(EmulatorBackupError::RestoreFailed(why)) = &result else {
        panic!("{result:?}");
    };
    assert!(why.contains("Nothing was changed"), "{why}");
    assert_eq!(
        read(&root.join("PSP/SAVEDATA/ULUS55555/DATA.BIN")),
        b"saved after the card"
    );
    assert_eq!(list_emulator_backups(store.path()).len(), 1);
}

#[test]
fn a_long_list_of_files_still_loads() {
    let profile = tempdir().unwrap();
    let store = tempdir().unwrap();
    let root = profile.path().join("ppsspp");
    ppsspp_profile(&root);
    let backup = backup_of(&root, store.path());
    let place = backup.places.iter().find(|p| p.snapshot.is_some()).unwrap();
    let folder = backup.storage_path.join(place.snapshot.as_ref().unwrap());
    // Over the 1 MiB settings limit, under the 4 MiB list limit.
    let mut list = fs::read(folder.join("manifest.json")).unwrap();
    list.extend(std::iter::repeat_n(b' ', 2 * 1024 * 1024));
    fs::write(folder.join("manifest.json"), list).unwrap();
    assert!(load_snapshot(&folder).is_ok());
}

#[test]
fn odd_contents_are_refused_and_empty_folders_come_back() {
    let profile = tempdir().unwrap();
    let store = tempdir().unwrap();
    let root = profile.path().join("ppsspp");
    ppsspp_profile(&root);
    // An empty folder inside the saves comes back with them.
    fs::create_dir_all(root.join("PSP/SAVEDATA/ULUS66666")).unwrap();
    let backup = backup_of(&root, store.path());
    fs::remove_dir(root.join("PSP/SAVEDATA/ULUS66666")).unwrap();
    restore_emulator_backup(
        &backup,
        store.path(),
        EmulatorUseStatus::NotDetected,
        saves_press(&backup),
    )
    .unwrap();
    assert!(root.join("PSP/SAVEDATA/ULUS66666").is_dir());
    // A file with a second name elsewhere.
    let elsewhere = profile.path().join("second-name.bin");
    fs::hard_link(root.join(SAVE), &elsewhere).unwrap();
    let result = back_up_emulator_for_shared(&request(StateEmulator::Ppsspp, &root, store.path()));
    assert!(
        matches!(&result, Err(EmulatorBackupError::CopyFailed(why)) if why.contains("hard link")),
        "{result:?}"
    );
    fs::remove_file(&elsewhere).unwrap();
    // A pipe.
    let pipe = root.join("PSP/SAVEDATA/ULUS00000/PIPE");
    let made = std::process::Command::new("mkfifo")
        .arg(&pipe)
        .status()
        .unwrap();
    assert!(made.success());
    let result = back_up_emulator_for_shared(&request(StateEmulator::Ppsspp, &root, store.path()));
    assert!(
        matches!(&result, Err(EmulatorBackupError::CopyFailed(why)) if why.contains("pipe")),
        "{result:?}"
    );
    // A shortcut in a folder on the way to a place.
    fs::remove_file(&pipe).unwrap();
    let moved = profile.path().join("psp-elsewhere");
    fs::rename(root.join("PSP"), &moved).unwrap();
    symlink(&moved, root.join("PSP")).unwrap();
    assert!(matches!(
        emulator_places(StateEmulator::Ppsspp, &root),
        EmulatorPlaces::NotKnown(_)
    ));
}

#[test]
fn rpcs3_takes_every_users_saves_and_its_save_states_and_knows_a_moved_folder() {
    let base = tempdir().unwrap();
    let root = base.path().join("rpcs3");
    write(&root.join("config.yml"), b"made-up");
    fs::create_dir_all(root.join("dev_hdd0/home/00000002/savedata")).unwrap();
    let EmulatorPlaces::Known(places) = places_with(StateEmulator::Rpcs3, &root, &Homes::default())
    else {
        panic!("known");
    };
    for folder in [
        "dev_hdd0/home/00000001/savedata",
        "dev_hdd0/home/00000002/savedata",
        "savestates",
    ] {
        assert!(
            places
                .iter()
                .any(|p| p.kind == PlaceKind::Saves && p.path == root.join(folder)),
            "{folder}"
        );
    }
    // The stock vfs.yml is the ordinary layout.
    write(
        &root.join("vfs.yml"),
        b"$(EmulatorDir): \"\"\n/dev_hdd0/: $(EmulatorDir)dev_hdd0/\n",
    );
    assert!(matches!(
        places_with(StateEmulator::Rpcs3, &root, &Homes::default()),
        EmulatorPlaces::Known(_)
    ));
    // The whole emulator folder moved elsewhere.
    write(
        &root.join("vfs.yml"),
        b"$(EmulatorDir): /media/ps3/\n/dev_hdd0/: $(EmulatorDir)dev_hdd0/\n",
    );
    assert!(matches!(
        places_with(StateEmulator::Rpcs3, &root, &Homes::default()),
        EmulatorPlaces::NotKnown(_)
    ));
}

#[test]
fn a_low_disk_refusal_says_earlier_backups_are_unchanged() {
    let message = EmulatorBackupError::InsufficientSpace {
        available: 1,
        required: 2,
    }
    .to_string();
    assert!(
        message.contains("earlier backups are unchanged"),
        "{message}"
    );
}

/// Owner rule (interrupted renames, 24 Dec): keep the newest save, never
/// overwrite or throw away progress, say plainly which is which.
fn stopped_restore_then_a_new_folder(root: &Path, store: &Path) {
    ppsspp_profile(root);
    let backup = backup_of(root, store);
    play_on(root);
    let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        restore_with(
            &backup,
            store,
            EmulatorUseStatus::NotDetected,
            saves_press(&backup),
            &PLENTY,
            &mut stop_at(Step::SetAside(0)),
        )
    }));
    assert!(stopped.is_err());
    // Before EmuWiz opens again, the emulator is started and saves anew.
    write(&root.join("PSP/SAVEDATA/ULUS44444/DATA.BIN"), b"new since");
}

#[test]
fn a_folder_made_after_a_stopped_restore_is_kept_beside_the_old_one_until_the_person_chooses() {
    let profile = tempdir().unwrap();
    let store = tempdir().unwrap();
    let root = profile.path().join("ppsspp");
    stopped_restore_then_a_new_folder(&root, store.path());
    let report = recover_interrupted_restores(StateEmulator::Ppsspp, &root, store.path()).unwrap();
    let [choice] = report.choices.as_slice() else {
        panic!("{report:?}");
    };
    assert_eq!(choice.kind, PlaceKind::Saves);
    assert_eq!(choice.place, root.join("PSP/SAVEDATA"));
    assert_eq!(
        choice.before_restore.files, 3,
        "two saves and the new one from before"
    );
    assert_eq!(choice.made_since.files, 1);
    let message = report.message().unwrap();
    assert!(
        message.contains("kept both") && message.contains("3 files") && message.contains("1 file"),
        "{message}"
    );
    // Nothing overwritten, nothing merged.
    assert_eq!(
        read(&root.join("PSP/SAVEDATA/ULUS44444/DATA.BIN")),
        b"new since"
    );
    assert!(!root.join(SAVE).exists());
    let aside = hidden_neighbours(&root.join("PSP"))
        .into_iter()
        .find(|name| name.contains("emuwiz-old"))
        .unwrap();
    assert_eq!(
        read(&root.join("PSP").join(&aside).join("ULUS00000/DATA.BIN")),
        b"newer progress"
    );
    // Backups and restores wait for the choice; asking again changes nothing.
    assert!(matches!(
        back_up_emulator_for_shared(&request(StateEmulator::Ppsspp, &root, store.path())),
        Err(EmulatorBackupError::NeedsAttention(_))
    ));
    let again = recover_interrupted_restores(StateEmulator::Ppsspp, &root, store.path()).unwrap();
    assert_eq!(again.choices.len(), 1);
    // The person keeps the folder made since; the earlier one becomes a backup.
    let kept = settle_choice(
        StateEmulator::Ppsspp,
        &root,
        store.path(),
        &root.join("PSP/SAVEDATA"),
        KeepFolder::MadeSince,
        EmulatorUseStatus::NotDetected,
    )
    .unwrap();
    assert_eq!(kept.purpose, BackupPurpose::KeptByChoice);
    assert_eq!(kept.files(), 3);
    assert_eq!(
        read(&root.join("PSP/SAVEDATA/ULUS44444/DATA.BIN")),
        b"new since"
    );
    assert!(!root.join(SAVE).exists());
    assert!(hidden_neighbours(&root.join("PSP")).is_empty());
    assert_eq!(
        recover_interrupted_restores(StateEmulator::Ppsspp, &root, store.path()).unwrap(),
        RecoveryReport::default()
    );
    // ...and can still be put back later.
    restore_emulator_backup(
        &kept,
        store.path(),
        EmulatorUseStatus::NotDetected,
        saves_press(&kept),
    )
    .unwrap();
    assert_eq!(read(&root.join(SAVE)), b"newer progress");
}

#[test]
fn choosing_the_folder_from_before_the_restore_keeps_the_new_one_as_a_backup() {
    let profile = tempdir().unwrap();
    let store = tempdir().unwrap();
    let root = profile.path().join("ppsspp");
    stopped_restore_then_a_new_folder(&root, store.path());
    let running = settle_choice(
        StateEmulator::Ppsspp,
        &root,
        store.path(),
        &root.join("PSP/SAVEDATA"),
        KeepFolder::BeforeRestore,
        EmulatorUseStatus::Running,
    );
    assert_eq!(running, Err(EmulatorBackupError::EmulatorRunning));
    let kept = settle_choice(
        StateEmulator::Ppsspp,
        &root,
        store.path(),
        &root.join("PSP/SAVEDATA"),
        KeepFolder::BeforeRestore,
        EmulatorUseStatus::NotDetected,
    )
    .unwrap();
    assert_eq!(kept.files(), 1);
    assert_eq!(read(&root.join(SAVE)), b"newer progress");
    assert!(!root.join("PSP/SAVEDATA/ULUS44444").exists());
    assert!(hidden_neighbours(&root.join("PSP")).is_empty());
    assert!(
        back_up_emulator_for_shared(&request(StateEmulator::Ppsspp, &root, store.path())).is_ok()
    );
}
