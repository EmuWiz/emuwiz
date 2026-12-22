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
    let folder = |profile: &PathBuf| profile.as_path();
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
