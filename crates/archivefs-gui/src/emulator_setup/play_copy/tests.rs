//! The rule every page follows, with explicit saved choices (never the
//! player's real choices file) and synthetic folders. Nothing is started.

use std::fs;
use std::os::unix::fs::PermissionsExt;

use super::*;

const PCSX2_FLATPAK: &str = "net.pcsx2.PCSX2";

fn native(folder: &str, program: &str) -> Candidate<PathBuf> {
    Candidate {
        profile: PathBuf::from(folder),
        program: PathBuf::from(program),
        launch: LaunchInstallation::Native,
    }
}

fn flatpak(folder: &str, app_id: &str) -> Candidate<PathBuf> {
    Candidate {
        profile: PathBuf::from(folder),
        program: PathBuf::from("/usr/bin/flatpak"),
        launch: LaunchInstallation::Flatpak {
            app_id: app_id.into(),
        },
    }
}

/// A native copy and a Flatpak copy of one emulator, as every writer sees
/// them (PCSX2 cards, PPSSPP packs, RPCS3 mods and packages, Cemu packs).
fn two_copies() -> Vec<Candidate<PathBuf>> {
    vec![
        native("/home/a/.config/emu", "/usr/bin/emu"),
        flatpak("/home/a/.var/app/org.emu.Emu/config/emu", "org.emu.Emu"),
    ]
}

fn chosen(choice: Choice) -> SavedChoice {
    SavedChoice {
        chosen: Some(choice),
        ..SavedChoice::default()
    }
}

#[test]
fn with_a_saved_choice_the_chosen_copy_is_the_one_every_page_acts_on() {
    let native_choice = chosen(Choice::Path {
        path: "/usr/bin/emu".into(),
    });
    assert_eq!(
        decide(two_copies(), &native_choice),
        PlayCopy::Exact(PathBuf::from("/home/a/.config/emu"))
    );
    let flatpak_choice = chosen(Choice::Flatpak {
        app_id: "org.emu.Emu".into(),
    });
    assert_eq!(
        decide(two_copies(), &flatpak_choice),
        PlayCopy::Exact(PathBuf::from("/home/a/.var/app/org.emu.Emu/config/emu"))
    );
}

#[test]
fn with_two_copies_and_none_chosen_the_page_asks_and_names_no_copy() {
    let answer = decide(two_copies(), &SavedChoice::default());
    assert_eq!(answer, PlayCopy::ChooseOne { copies: 2 });
    assert!(answer.exact().is_none());
    assert_eq!(
        answer.sentence("PPSSPP").as_deref(),
        Some("More than one PPSSPP is set up. Choose the one Play uses in Emulator Setup.")
    );
}

#[test]
fn unreadable_choices_are_never_read_as_nothing_chosen() {
    let saved = SavedChoice {
        unreadable: Some("/cfg/emulator_install_choice.json.unreadable".into()),
        ..SavedChoice::default()
    };
    // Even one copy is not taken: the player may have chosen another.
    let one = vec![native("/home/a/.config/emu", "/usr/bin/emu")];
    let answer = decide(one, &saved);
    assert_eq!(
        answer,
        PlayCopy::ChoicesUnreadable {
            kept_copy: "/cfg/emulator_install_choice.json.unreadable".into()
        }
    );
    assert_eq!(
        answer.sentence("RPCS3").as_deref(),
        Some(
            "EmuWiz could not read your saved emulator choices (a copy is kept at /cfg/emulator_install_choice.json.unreadable), so it will not guess which RPCS3 to use. Open Emulator Setup."
        )
    );
}

#[test]
fn a_chosen_copy_that_is_gone_is_refused_and_no_other_copy_is_guessed() {
    let saved = SavedChoice {
        chosen: Some(Choice::Path {
            path: "/media/usb/emu/emu".into(),
        }),
        problem: Some(ChosenCopyProblem::PlaceUnavailable {
            folder: "/media/usb/emu".into(),
        }),
        ..SavedChoice::default()
    };
    let answer = decide(two_copies(), &saved);
    assert_eq!(
        answer.sentence("Cemu").as_deref(),
        Some(
            "The Cemu you chose can't be used: it is in /media/usb/emu, which isn't available. Open Emulator Setup to choose again."
        )
    );
    let gone = SavedChoice {
        problem: Some(ChosenCopyProblem::Gone),
        ..saved
    };
    assert_eq!(
        decide(two_copies(), &gone),
        PlayCopy::ChosenUnusable {
            reason: "it can't be found".into()
        }
    );
}

#[test]
fn nothing_startable_and_nothing_chosen_is_not_found() {
    assert_eq!(
        decide::<PathBuf>(Vec::new(), &SavedChoice::default()),
        PlayCopy::NotFound
    );
}

#[test]
fn a_write_is_refused_when_the_copy_play_uses_changed_since_the_plan() {
    let planned = Path::new("/home/a/.config/emu");
    let folder = PathBuf::as_path;
    let same = PlayCopy::Exact(PathBuf::from("/home/a/.config/emu"));
    assert_eq!(still_the_copy("PCSX2", planned, &same, folder), Ok(()));
    let refused = Err(
        "The PCSX2 Play uses changed since this page was opened. Nothing was changed. Look again."
            .to_string(),
    );
    let other = PlayCopy::Exact(PathBuf::from("/home/a/.var/app/org.emu.Emu/config/emu"));
    assert_eq!(still_the_copy("PCSX2", planned, &other, folder), refused);
    for now in [
        PlayCopy::ChooseOne { copies: 2 },
        PlayCopy::NotFound,
        PlayCopy::ChosenUnusable {
            reason: "it can't be found".into(),
        },
    ] {
        assert_eq!(still_the_copy("PCSX2", planned, &now, folder), refused);
    }
}

fn program(path: PathBuf) -> PathBuf {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, b"#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// A native PCSX2 on a private PATH and the user Flatpak, each with its own
/// settings folder, all inside a temporary folder.
#[test]
fn pcsx2_native_beside_its_flatpak_follows_the_saved_choice_with_play_s_binding() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let bin = root.join("bin");
    let native_program = program(bin.join("pcsx2-qt"));
    program(bin.join("flatpak"));
    let roots = Pcsx2ProfileDiscoveryRoots {
        home: root.join("home"),
        xdg_config_home: root.join("config"),
        xdg_data_home: root.join("data"),
        documents_home: root.join("home/Documents"),
        flatpak_system_root: root.join("system-flatpak/flatpak"),
        appimage_directory: None,
        portable_configuration_roots: Vec::new(),
        explicit_executables: Vec::new(),
        path_override: Some(vec![bin]),
    };
    let native_settings = roots.xdg_config_home.join("PCSX2");
    let flatpak_settings = roots
        .home
        .join(".var/app")
        .join(PCSX2_FLATPAK)
        .join("config/PCSX2");
    for folder in [&native_settings, &flatpak_settings] {
        fs::create_dir_all(folder.join("inis")).unwrap();
    }
    let metadata = roots
        .xdg_data_home
        .join("flatpak/app")
        .join(PCSX2_FLATPAK)
        .join("current/active/metadata");
    fs::create_dir_all(metadata.parent().unwrap()).unwrap();
    fs::write(metadata, b"[Application]\n").unwrap();

    // The finders are told to ignore the real choices file; the choice is
    // the explicit one passed in.
    let answer = |saved: SavedChoice| {
        emulator_install_choice::without_choice(|| pcsx2_play_copy(&roots, &saved))
            .map(|profile| profile.configuration_path)
    };
    assert_eq!(
        answer(chosen(Choice::Path {
            path: native_program.clone()
        })),
        PlayCopy::Exact(native_settings.clone())
    );
    assert_eq!(
        answer(chosen(Choice::Flatpak {
            app_id: PCSX2_FLATPAK.into()
        })),
        PlayCopy::Exact(flatpak_settings)
    );
    assert_eq!(
        answer(SavedChoice::default()),
        PlayCopy::ChooseOne { copies: 2 }
    );
    let gone = SavedChoice {
        chosen: Some(Choice::Path {
            path: root.join("removed/pcsx2-qt"),
        }),
        problem: Some(ChosenCopyProblem::Gone),
        ..SavedChoice::default()
    };
    assert!(matches!(answer(gone), PlayCopy::ChosenUnusable { .. }));
}

// ---------------------------------------------------------------------
// Each writer with two copies, through Play's real discovery and binding
// ---------------------------------------------------------------------

const PPSSPP_FLATPAK: &str = "org.ppsspp.PPSSPP";
const RPCS3_FLATPAK: &str = "net.rpcs3.RPCS3";

/// A user Flatpak deployment of `app_id`, as Flatpak itself records it.
fn flatpak_deployed(data_home: &Path, app_id: &str) {
    let metadata = data_home
        .join("flatpak/app")
        .join(app_id)
        .join("current/active/metadata");
    fs::create_dir_all(metadata.parent().unwrap()).unwrap();
    fs::write(metadata, b"[Application]\n").unwrap();
}

fn write_file(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

/// Every file under `folder` with its bytes: a refused write changes none.
fn snapshot(folder: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut found = Vec::new();
    let mut pending = vec![folder.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                let bytes = fs::read(&path).unwrap();
                found.push((path, bytes));
            }
        }
    }
    found.sort();
    found
}

fn gone_choice(root: &Path, program: &str) -> SavedChoice {
    SavedChoice {
        chosen: Some(Choice::Path {
            path: root.join("removed").join(program),
        }),
        problem: Some(ChosenCopyProblem::Gone),
        ..SavedChoice::default()
    }
}

/// PPSSPP texture packs: a native PPSSPP on a private PATH and the user
/// Flatpak, each with its own settings folder. The page's install runs on
/// a worker whose first step is `install_target_unchanged`; that recheck is
/// what is driven here (the worker closure itself is not callable alone).
#[test]
fn ppsspp_native_beside_its_flatpak_packs_go_only_to_the_chosen_copy() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let bin = root.join("bin");
    let native_program = program(bin.join("ppsspp"));
    program(bin.join("flatpak"));
    let home = root.join("home");
    let roots = PpssppProfileDiscoveryRoots {
        xdg_config_home: home.join(".config"),
        xdg_data_home: home.join(".local/share"),
        home: home.clone(),
        explicit_configuration_roots: Vec::new(),
        portable_configuration_roots: Vec::new(),
        explicit_executables: Vec::new(),
        known_version_outputs: Default::default(),
        appimage_directory: None,
        path_override: Some(vec![bin]),
    };
    let native_settings = roots.xdg_config_home.join("ppsspp");
    let flatpak_settings = home
        .join(".var/app")
        .join(PPSSPP_FLATPAK)
        .join("config/ppsspp");
    for folder in [&native_settings, &flatpak_settings] {
        write_file(&folder.join("PSP/SYSTEM/ppsspp.ini"), b"[General]\n");
    }
    flatpak_deployed(&roots.xdg_data_home, PPSSPP_FLATPAK);
    let answer = |saved: SavedChoice| {
        emulator_install_choice::without_choice(|| ppsspp_play_copy(&roots, &saved))
    };
    let folder = |answer: &PlayCopy<PpssppProfile>| {
        answer
            .exact()
            .map(|profile| profile.configuration_path.clone())
    };

    // (a) The chosen copy is the one, with its own settings folder.
    let native = answer(chosen(Choice::Path {
        path: native_program,
    }));
    let flatpak = answer(chosen(Choice::Flatpak {
        app_id: PPSSPP_FLATPAK.into(),
    }));
    assert_eq!(folder(&native), Some(native_settings.clone()));
    assert_eq!(folder(&flatpak), Some(flatpak_settings.clone()));

    // (b) None chosen: the page asks, and the install's recheck refuses
    // before anything is written.
    let before = (snapshot(&native_settings), snapshot(&flatpak_settings));
    let unchosen = answer(SavedChoice::default());
    assert_eq!(
        unchosen.without_profile(),
        PlayCopy::ChooseOne { copies: 2 }
    );
    let refused = Err(changed_sentence("PPSSPP"));
    assert_eq!(
        crate::ppsspp_texture_mod_page::install_target_unchanged(&native_settings, &unchosen),
        refused
    );
    assert_eq!(
        (snapshot(&native_settings), snapshot(&flatpak_settings)),
        before
    );

    // (c) Planned for the native copy, Play now uses the Flatpak: refused.
    assert_eq!(
        crate::ppsspp_texture_mod_page::install_target_unchanged(&native_settings, &native),
        Ok(())
    );
    assert_eq!(
        crate::ppsspp_texture_mod_page::install_target_unchanged(&native_settings, &flatpak),
        refused
    );
    assert!(matches!(
        answer(gone_choice(root, "ppsspp")),
        PlayCopy::ChosenUnusable { .. }
    ));
}

/// A native RPCS3 on a private PATH and the user Flatpak, each with its own
/// settings folder (`config.yml`).
struct Rpcs3Machine {
    _temp: tempfile::TempDir,
    root: PathBuf,
    roots: Rpcs3ProfileDiscoveryRoots,
    native_program: PathBuf,
    native_settings: PathBuf,
    flatpak_settings: PathBuf,
}

fn rpcs3_machine() -> Rpcs3Machine {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    let bin = root.join("bin");
    let native_program = program(bin.join("rpcs3"));
    program(bin.join("flatpak"));
    let home = root.join("home");
    let roots = Rpcs3ProfileDiscoveryRoots {
        xdg_config_home: home.join(".config"),
        xdg_data_home: home.join(".local/share"),
        home: home.clone(),
        explicit_configuration_roots: Vec::new(),
        portable_configuration_roots: Vec::new(),
        explicit_executables: Vec::new(),
        known_version_outputs: Default::default(),
        appimage_directory: None,
        selected_executable: None,
        path_override: Some(vec![bin]),
    };
    let native_settings = roots.xdg_config_home.join("rpcs3");
    let flatpak_settings = home
        .join(".var/app")
        .join(RPCS3_FLATPAK)
        .join("config/rpcs3");
    for folder in [&native_settings, &flatpak_settings] {
        write_file(&folder.join("config.yml"), b"Core:\n");
    }
    flatpak_deployed(&roots.xdg_data_home, RPCS3_FLATPAK);
    Rpcs3Machine {
        _temp: temp,
        root,
        roots,
        native_program,
        native_settings,
        flatpak_settings,
    }
}

impl Rpcs3Machine {
    fn answer(&self, saved: SavedChoice) -> PlayCopy<Rpcs3Profile> {
        emulator_install_choice::without_choice(|| rpcs3_play_copy(&self.roots, &saved))
    }

    fn native(&self) -> PlayCopy<Rpcs3Profile> {
        self.answer(chosen(Choice::Path {
            path: self.native_program.clone(),
        }))
    }

    fn flatpak(&self) -> PlayCopy<Rpcs3Profile> {
        self.answer(chosen(Choice::Flatpak {
            app_id: RPCS3_FLATPAK.into(),
        }))
    }
}

/// RPCS3 ordinary mods: the install runs `install_after_check`, which is
/// driven here with an install that would write into the folder.
#[test]
fn rpcs3_native_beside_its_flatpak_mods_go_only_to_the_chosen_copy() {
    use crate::rpcs3_ordinary_mod_page::{install_after_check, install_target_unchanged};
    let machine = rpcs3_machine();
    let folder = |answer: &PlayCopy<Rpcs3Profile>| {
        answer
            .exact()
            .map(|profile| profile.configuration_path.clone())
    };
    let native = machine.native();
    let flatpak = machine.flatpak();
    // (a)
    assert_eq!(folder(&native), Some(machine.native_settings.clone()));
    assert_eq!(folder(&flatpak), Some(machine.flatpak_settings.clone()));

    // (b) None chosen: asked, and the install never runs.
    let unchosen = machine.answer(SavedChoice::default());
    assert_eq!(
        unchosen.without_profile(),
        PlayCopy::ChooseOne { copies: 2 }
    );
    let before = (
        snapshot(&machine.native_settings),
        snapshot(&machine.flatpak_settings),
    );
    let mut installed = false;
    let result = install_after_check(&machine.native_settings, &unchosen, || {
        installed = true;
        fs::write(machine.native_settings.join("mod.bin"), b"mod").map_err(|e| e.to_string())
    });
    assert_eq!(result, Err(changed_sentence("RPCS3")));
    assert!(!installed);
    assert_eq!(
        (
            snapshot(&machine.native_settings),
            snapshot(&machine.flatpak_settings)
        ),
        before
    );

    // (c)
    assert_eq!(
        install_target_unchanged(&machine.native_settings, &native),
        Ok(())
    );
    assert_eq!(
        install_target_unchanged(&machine.native_settings, &flatpak),
        Err(changed_sentence("RPCS3"))
    );
    assert!(matches!(
        machine.answer(gone_choice(&machine.root, "rpcs3")),
        PlayCopy::ChosenUnusable { .. }
    ));
}

/// PS3 packages: `start` installs with the emulator of a fresh check. The
/// pure parts are driven: which settings folder a package would go to (or
/// the sentence instead) and the recheck against the previewed folder.
/// `start` itself would launch RPCS3's installer, so it is not called.
#[test]
fn rpcs3_native_beside_its_flatpak_packages_go_only_to_the_chosen_copy() {
    use crate::launch_readiness_page::ps3_package::{
        install_target_unchanged, package_target_folder,
    };
    let machine = rpcs3_machine();
    // (a)
    assert_eq!(
        package_target_folder(machine.native()),
        Ok(machine.native_settings.clone())
    );
    assert_eq!(
        package_target_folder(machine.flatpak()),
        Ok(machine.flatpak_settings.clone())
    );
    // (b) None chosen: no emulator, so there is nothing to start.
    assert_eq!(
        package_target_folder(machine.answer(SavedChoice::default())),
        Err(
            "More than one RPCS3 is set up. Choose the one Play uses in Emulator Setup."
                .to_string()
        )
    );
    // (c)
    assert_eq!(
        install_target_unchanged(
            Some(machine.native_settings.as_path()),
            &machine.native_settings
        ),
        Ok(())
    );
    assert_eq!(
        install_target_unchanged(
            Some(machine.native_settings.as_path()),
            &machine.flatpak_settings
        ),
        Err(changed_sentence("RPCS3"))
    );
    assert_eq!(
        install_target_unchanged(None, &machine.flatpak_settings),
        Err(changed_sentence("RPCS3"))
    );
}

/// Cemu graphic packs. Cemu's discovery offers no Flatpak program, and a
/// native program comes only from the real `PATH`, so two different
/// programs cannot be set up here without touching the process
/// environment. The two copies are two portable settings folders started
/// by one EmuWiz-known AppImage: the program alone cannot tell them apart,
/// so even with it chosen the page asks and nothing is written.
#[test]
fn cemu_two_settings_folders_are_never_guessed_and_packs_go_only_to_the_one() {
    use crate::cemu_graphic_pack_page::{install_after_check, install_target_unchanged};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let apps = root.join("apps");
    let appimage = program(apps.join("Cemu.AppImage"));
    let folder_a = root.join("portable-a");
    let folder_b = root.join("portable-b");
    for folder in [&folder_a, &folder_b] {
        fs::create_dir_all(folder).unwrap();
    }
    let roots = |portable: Vec<PathBuf>| CemuProfileDiscoveryRoots {
        home: root.join("home"),
        xdg_config_home: root.join("home/.config"),
        explicit_configuration_roots: Vec::new(),
        portable_configuration_roots: portable,
        explicit_executables: Vec::new(),
        known_version_outputs: Default::default(),
        appimage_directory: Some(apps.clone()),
    };
    let answer = |portable: Vec<PathBuf>, saved: SavedChoice| {
        emulator_install_choice::without_choice(|| cemu_play_copy(&roots(portable), &saved))
    };
    let the_program = || {
        chosen(Choice::Path {
            path: appimage.clone(),
        })
    };
    let both = vec![folder_a.clone(), folder_b.clone()];

    // (a) One settings folder for the chosen program: that folder.
    let only_a = answer(vec![folder_a.clone()], the_program());
    let only_b = answer(vec![folder_b.clone()], the_program());
    assert_eq!(
        only_a
            .exact()
            .map(|profile| profile.configuration_path.clone()),
        Some(folder_a.clone())
    );

    // (b) Two folders, none chosen (or only the shared program chosen):
    // asked, and the install never runs.
    let unchosen = answer(both.clone(), SavedChoice::default());
    assert_eq!(
        unchosen.without_profile(),
        PlayCopy::ChooseOne { copies: 2 }
    );
    assert_eq!(
        answer(both, the_program()).without_profile(),
        PlayCopy::ChooseOne { copies: 2 }
    );
    let before = (snapshot(&folder_a), snapshot(&folder_b));
    let mut installed = false;
    let result = install_after_check(&folder_a, &unchosen, || {
        installed = true;
        fs::write(folder_a.join("pack.txt"), b"pack").map_err(|e| e.to_string())
    });
    assert_eq!(result, Err(changed_sentence("Cemu")));
    assert!(!installed);
    assert_eq!((snapshot(&folder_a), snapshot(&folder_b)), before);

    // (c)
    assert_eq!(install_target_unchanged(&folder_a, &only_a), Ok(()));
    assert_eq!(
        install_target_unchanged(&folder_a, &only_b),
        Err(changed_sentence("Cemu"))
    );
    assert!(matches!(
        answer(vec![folder_a.clone()], gone_choice(root, "Cemu.AppImage")),
        PlayCopy::ChosenUnusable { .. }
    ));
}
