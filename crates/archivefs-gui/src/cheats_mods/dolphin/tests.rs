//! Dolphin cheats go only into the Dolphin Play starts. Synthetic folders,
//! choices in memory (never the player's choices file); nothing is started.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use archivefs_core::emulator_install_choice::{Choice, set_in_memory_for_test};
use archivefs_core::patch_manager::{
    DolphinLocalDiscoveryRoots, DolphinProfileDiscoveryRoots, EmulatorProfileSelection,
    discover_dolphin_profiles, select_dolphin_profile,
};

use super::*;
use crate::emulator_setup::play_copy::{SavedChoice, dolphin_play_copy};

fn executable(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, b"not executed").unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// Two Dolphin AppImages in their own folders, each with a `User/` folder
/// Play passes with `-u`, and an old `~/.config/dolphin-emu` the cheat page
/// used to pick on its own.
struct Machine {
    _home: tempfile::TempDir,
    root: PathBuf,
    a_image: PathBuf,
    a_user: PathBuf,
    b_image: PathBuf,
    b_user: PathBuf,
    old_folder: PathBuf,
}

fn machine() -> Machine {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().to_path_buf();
    let apps = root.join("home/Applications");
    let a_image = apps.join("Dolphin/Dolphin.AppImage");
    let b_image = apps.join("Dolphin-B/Dolphin.AppImage");
    for image in [&a_image, &b_image] {
        executable(image);
        let user = image.parent().unwrap().join("User");
        fs::create_dir_all(user.join("Config")).unwrap();
        fs::create_dir_all(user.join("GameSettings")).unwrap();
        fs::write(user.join("Config/Dolphin.ini"), b"[Core]\n").unwrap();
        // A User folder entered by hand is also a credible cheat folder.
        fs::write(user.join("Dolphin.ini"), b"[Core]\n").unwrap();
    }
    let old_folder = root.join("config/dolphin-emu");
    fs::create_dir_all(old_folder.join("GameSettings")).unwrap();
    fs::write(old_folder.join("Dolphin.ini"), b"[Core]\n").unwrap();
    Machine {
        a_user: apps.join("Dolphin/User"),
        b_user: apps.join("Dolphin-B/User"),
        _home: home,
        root,
        a_image,
        b_image,
        old_folder,
    }
}

impl Machine {
    /// Play's roots, following the choice set in memory.
    fn play_roots(&self) -> DolphinLocalDiscoveryRoots {
        DolphinLocalDiscoveryRoots {
            home: self.root.join("home"),
            xdg_config_home: self.root.join("config"),
            xdg_data_home: self.root.join("data"),
            explicit_configuration_roots: Vec::new(),
            portable_configuration_roots: Vec::new(),
            explicit_executables: Vec::new(),
            known_version_outputs: BTreeMap::new(),
            appimage_directory: None,
            dolphin_emu_userpath_override: None,
            path_override: Some(Vec::new()),
            follow_choice: true,
        }
    }

    /// The Dolphin Play uses with `choice` saved.
    fn play(&self, choice: Option<Choice>) -> PlayCopy<DolphinLocalProfile> {
        set_in_memory_for_test("Dolphin", choice.clone());
        let saved = SavedChoice {
            chosen: choice,
            ..SavedChoice::default()
        };
        dolphin_play_copy(&self.play_roots(), &saved)
    }

    /// The cheat page's scan, as the worker runs it: Play's folder added,
    /// every other folder marked; A's `User/` entered by hand.
    fn cheat_scan(&self, play: &PlayCopy<DolphinLocalProfile>) -> DolphinProfileDiscovery {
        let roots = DolphinProfileDiscoveryRoots {
            home: self.root.join("home"),
            xdg_config_home: self.root.join("config"),
            xdg_data_home: self.root.join("data"),
            flatpak_system_root: self.root.join("system"),
            explicit_configuration_roots: vec![self.a_user.clone()],
            running_commands: Vec::new(),
            selected_launch_commands: Vec::new(),
            selected_executable: None,
            play_copy: play_copy_folders(play),
        };
        let mut discovery = discover_dolphin_profiles(&roots).unwrap();
        keep_only_play_copy(&mut discovery, play);
        discovery
    }
}

fn picked_folder(discovery: &DolphinProfileDiscovery) -> Option<PathBuf> {
    match select_dolphin_profile(discovery, None) {
        EmulatorProfileSelection::Auto { profile_id, .. } => discovery
            .profiles
            .iter()
            .find(|profile| profile.profile_id == profile_id)
            .map(|profile| profile.configuration_path.clone()),
        _ => None,
    }
}

/// Cheats go into the chosen AppImage's `User/` folder (the one Play passes
/// with `-u`), which the cheat page now finds and picks on its own; another
/// copy's folder, and the old `~/.config/dolphin-emu`, are refused.
#[test]
fn cheats_go_to_the_chosen_appimage_user_folder_and_never_another_copy() {
    let machine = machine();
    for (chosen, own, other) in [
        (&machine.b_image, &machine.b_user, &machine.a_user),
        (&machine.a_image, &machine.a_user, &machine.b_user),
    ] {
        let play = machine.play(Some(Choice::Path {
            path: chosen.clone(),
        }));
        assert_eq!(
            play.same_copy().map(|copy| copy.folder.clone()),
            Some(own.clone()),
            "{play:?}"
        );
        let discovery = machine.cheat_scan(&play);
        assert_eq!(picked_folder(&discovery).as_ref(), Some(own));
        assert_eq!(
            discovery
                .profiles
                .iter()
                .filter(|profile| profile.eligible)
                .count(),
            1,
            "{discovery:?}"
        );
        assert!(not_play_copy_reason(&discovery).is_none());

        let find: DolphinCheatPlayCopy = Arc::new(move || play.clone());
        assert_eq!(writes_into_play_copy(own, Some(&find)), Ok(()));
        for refused in [other, &machine.old_folder] {
            let refusal = writes_into_play_copy(refused, Some(&find)).unwrap_err();
            assert!(refusal.contains("Play uses the Dolphin in"), "{refusal}");
            assert!(refusal.contains("Emulator Setup"), "{refusal}");
        }
    }
    set_in_memory_for_test("Dolphin", None);
}

/// Two AppImages and none chosen: Play would ask, so no folder takes cheats
/// and the page offers Emulator Setup; the old folder is never taken on its
/// own.
#[test]
fn with_two_dolphins_and_none_chosen_nothing_is_written_and_setup_is_offered() {
    let machine = machine();
    let play = machine.play(None);
    assert!(matches!(play, PlayCopy::ChooseOne { .. }), "{play:?}");
    let discovery = machine.cheat_scan(&play);
    assert_eq!(picked_folder(&discovery), None);
    let reason = not_play_copy_reason(&discovery).expect("the page explains");
    assert!(reason.contains("Emulator Setup"), "{reason}");
    let find: DolphinCheatPlayCopy = Arc::new(move || play.clone());
    for folder in [&machine.a_user, &machine.b_user, &machine.old_folder] {
        assert!(writes_into_play_copy(folder, Some(&find)).is_err());
    }
    set_in_memory_for_test("Dolphin", None);
}
