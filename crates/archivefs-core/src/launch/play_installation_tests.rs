//! PCSX2 cases of the shared answer: saved program, saved Flatpak beside a
//! native copy, saved copy gone, profile gone. No program is ever started.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

use super::*;
use crate::emulator_install_choice::{Choice, set_in_memory_for_test, test_guard};
use crate::patch_manager::{
    Pcsx2InstallationType, Pcsx2ProfileDiscoveryRoots, XemuProfileDiscoveryRoots,
    discover_pcsx2_profiles,
};

const FLATPAK_ID: &str = "net.pcsx2.PCSX2";

fn program(path: PathBuf) -> PathBuf {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, b"#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn settings(folder: &Path) {
    fs::create_dir_all(folder.join("inis")).unwrap();
}

struct Machine {
    _temp: TempDir,
    roots: Pcsx2ProfileDiscoveryRoots,
    native: PathBuf,
    native_settings: PathBuf,
    flatpak_settings: PathBuf,
}

/// A native `pcsx2-qt` on PATH with its settings, and optionally the user
/// Flatpak with its own settings.
fn machine(with_flatpak: bool) -> Machine {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let bin = root.join("bin");
    let native = program(bin.join("pcsx2-qt"));
    let roots = Pcsx2ProfileDiscoveryRoots {
        home: root.join("home"),
        xdg_config_home: root.join("config"),
        xdg_data_home: root.join("data"),
        documents_home: root.join("home/Documents"),
        flatpak_system_root: root.join("system-flatpak/flatpak"),
        appimage_directory: None,
        portable_configuration_roots: Vec::new(),
        explicit_executables: Vec::new(),
        path_override: Some(vec![bin.clone()]),
    };
    let native_settings = roots.xdg_config_home.join("PCSX2");
    settings(&native_settings);
    let flatpak_settings = roots
        .home
        .join(".var/app")
        .join(FLATPAK_ID)
        .join("config/PCSX2");
    if with_flatpak {
        program(bin.join("flatpak"));
        settings(&flatpak_settings);
        let metadata = roots
            .xdg_data_home
            .join("flatpak/app")
            .join(FLATPAK_ID)
            .join("current/active/metadata");
        fs::create_dir_all(metadata.parent().unwrap()).unwrap();
        fs::write(metadata, b"[Application]\n").unwrap();
    }
    Machine {
        _temp: temp,
        roots,
        native,
        native_settings,
        flatpak_settings,
    }
}

fn profile_id(machine: &Machine, kind: Pcsx2InstallationType) -> String {
    discover_pcsx2_profiles(&machine.roots)
        .unwrap()
        .profiles
        .into_iter()
        .find(|profile| profile.installation_type == kind)
        .unwrap_or_else(|| panic!("no {kind:?} profile"))
        .profile_id
}

fn exact(answer: PlayInstallation) -> PlayInstallationFacts {
    match answer {
        PlayInstallation::Exact(facts) => *facts,
        other => panic!("expected Exact, got {other:?}"),
    }
}

#[test]
fn a_saved_program_is_the_installation_and_settings_play_uses() {
    let _guard = test_guard();
    let machine = machine(false);
    set_in_memory_for_test(
        "PCSX2",
        Some(Choice::Path {
            path: machine.native.clone(),
        }),
    );
    let id = profile_id(&machine, Pcsx2InstallationType::Native);
    let answer = pcsx2(&id, &machine.roots);
    set_in_memory_for_test("PCSX2", None);
    let facts = exact(answer);
    assert_eq!(facts.kind, InstallKind::Native);
    assert_eq!(facts.display_name, "PCSX2");
    assert_eq!(facts.program, machine.native);
    assert_eq!(facts.launch, LaunchInstallation::Native);
    assert_eq!(facts.settings_folder, machine.native_settings);
    assert_eq!(facts.profile_id, id);
}

#[test]
fn a_saved_flatpak_beside_a_native_copy_is_the_flatpak_and_its_own_settings() {
    let _guard = test_guard();
    let machine = machine(true);
    set_in_memory_for_test(
        "PCSX2",
        Some(Choice::Flatpak {
            app_id: FLATPAK_ID.into(),
        }),
    );
    let flatpak = pcsx2(
        &profile_id(&machine, Pcsx2InstallationType::FlatpakUser),
        &machine.roots,
    );
    let native = pcsx2(
        &profile_id(&machine, Pcsx2InstallationType::Native),
        &machine.roots,
    );
    set_in_memory_for_test("PCSX2", None);
    let facts = exact(flatpak);
    assert_eq!(
        facts.kind,
        InstallKind::Flatpak {
            app_id: FLATPAK_ID.into(),
            scope: FlatpakScope::User
        }
    );
    assert_eq!(
        facts.launch,
        LaunchInstallation::Flatpak {
            app_id: FLATPAK_ID.into()
        }
    );
    assert_eq!(facts.settings_folder, machine.flatpak_settings);
    assert_eq!(facts.display_name, "PCSX2, Flatpak");
    // With the Flatpak chosen, the native settings folder no longer has a
    // program Play would start, so no panel may write there for Play.
    assert!(
        matches!(native, PlayInstallation::Gone { .. }),
        "{native:?}"
    );
}

#[test]
fn a_saved_copy_that_has_gone_is_refused_and_no_other_copy_starts() {
    let _guard = test_guard();
    let machine = machine(false);
    let gone_program = PathBuf::from("/nonexistent/emuwiz-test/pcsx2-qt");
    let native = profile_id(&machine, Pcsx2InstallationType::Native);
    set_in_memory_for_test("PCSX2", Some(Choice::Path { path: gone_program }));
    let fallback = pcsx2(&native, &machine.roots);
    set_in_memory_for_test("PCSX2", None);

    // The finders keep only the chosen copy (#1189), so a gone choice
    // leaves nothing to start: Play refuses and the player chooses again.
    assert!(
        matches!(fallback, PlayInstallation::Gone { .. }),
        "{fallback:?}"
    );
}

#[test]
fn a_settings_folder_that_has_gone_offers_no_changes() {
    let _guard = test_guard();
    let machine = machine(false);
    set_in_memory_for_test("PCSX2", None);
    let answer = pcsx2("no-such-profile", &machine.roots);
    assert!(
        matches!(answer, PlayInstallation::Gone { .. }),
        "{answer:?}"
    );
}

#[test]
fn two_unrelated_programs_for_one_profile_are_ambiguous_not_guessed() {
    let _guard = test_guard();
    let mut machine = machine(false);
    let second = program(machine._temp.path().join("bin2/pcsx2-qt"));
    machine
        .roots
        .path_override
        .as_mut()
        .unwrap()
        .push(second.parent().unwrap().to_path_buf());
    set_in_memory_for_test("PCSX2", None);
    let answer = pcsx2(
        &profile_id(&machine, Pcsx2InstallationType::Native),
        &machine.roots,
    );
    assert!(
        matches!(answer, PlayInstallation::Ambiguous { .. }),
        "{answer:?}"
    );
}

#[test]
fn an_emulator_not_wired_yet_keeps_its_panels_as_they_are() {
    let candidate = LaunchCandidate {
        target: LaunchTarget::Standalone {
            adapter_id: "mgba",
            profile_id: "any".into(),
            profile_path: None,
        },
        content: crate::launch::planning::LaunchContentRef {
            kind: None,
            container: None,
            resolved_path: None,
            requires_mount: false,
            provenance: "test".into(),
        },
        firmware: crate::launch::readiness::FirmwareReadiness::NotRequired,
        blockers: vec![],
        warnings: vec![],
        readiness: crate::launch::readiness::LaunchReadiness::Ready,
        preference: crate::launch::planning::CandidatePreference::SoleEligible,
    };
    assert_eq!(
        installation_for_play(&candidate),
        PlayInstallation::NotYetShared {
            emulator: "mgba".into()
        }
    );
}

#[test]
fn every_copy_gets_one_short_name_and_a_renamed_program_keeps_its_own() {
    let flatpak = InstallKind::Flatpak {
        app_id: "app.xemu.xemu".into(),
        scope: FlatpakScope::User,
    };
    let folder = Path::new("/home/a/.local/share/xemu/xemu");
    assert_eq!(
        display_name(
            "xemu",
            "xemu",
            &InstallKind::Native,
            Path::new("/home/a/Applications/xemu-kvm"),
            folder
        ),
        "xemu-kvm"
    );
    assert_eq!(
        display_name(
            "xemu",
            "xemu",
            &flatpak,
            Path::new("/usr/bin/flatpak"),
            folder
        ),
        "xemu, Flatpak"
    );
    assert_eq!(
        display_name(
            "xemu",
            "xemu",
            &InstallKind::AppImage,
            Path::new("/a/Xemu.AppImage"),
            folder
        ),
        "xemu, AppImage"
    );
    assert_eq!(
        display_name(
            "xemu",
            "xemu",
            &InstallKind::Native,
            Path::new("/usr/bin/xemu"),
            folder
        ),
        "xemu"
    );
}

/// The owner's Xbox setup: xemu-kvm in ~/Applications, the standard AppImage
/// as a link beside it, and the Flatpak, each with its own drive.
struct Xbox {
    _temp: TempDir,
    roots: XemuProfileDiscoveryRoots,
    kvm: PathBuf,
    kvm_drive: PathBuf,
    flatpak_drive: PathBuf,
}

fn xbox() -> Xbox {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let applications = home.join("Applications");
    let kvm = program(applications.join("xemu-kvm"));
    let appimage = program(applications.join("Xemu/Xemu.AppImage"));
    std::os::unix::fs::symlink(&appimage, applications.join("xemu.AppImage")).unwrap();
    let native = home.join(".local/share/xemu/xemu");
    let kvm_drive = native.join("xbox_hdd.qcow2");
    let flatpak_folder = home.join(".var/app/app.xemu.xemu/data/xemu/xemu");
    let flatpak_drive = flatpak_folder.join("xbox_hdd.qcow2");
    for (folder, drive) in [(&native, &kvm_drive), (&flatpak_folder, &flatpak_drive)] {
        fs::create_dir_all(folder).unwrap();
        fs::write(drive, b"drive").unwrap();
        fs::write(
            folder.join("xemu.toml"),
            format!(
                "[sys.files]\nhdd_path = '{}'\neeprom_path = '{}'\n",
                drive.display(),
                folder.join("eeprom.bin").display()
            ),
        )
        .unwrap();
    }
    fs::create_dir_all(home.join(".local/share/flatpak/app/app.xemu.xemu")).unwrap();
    let roots = XemuProfileDiscoveryRoots {
        xdg_config_home: home.join(".config"),
        xdg_data_home: home.join(".local/share"),
        home,
        explicit_configuration_roots: Vec::new(),
        portable_configuration_roots: Vec::new(),
        explicit_executables: Vec::new(),
        known_version_outputs: std::collections::BTreeMap::new(),
        appimage_directory: None,
        path_override: Some(Vec::new()),
    };
    Xbox {
        _temp: temp,
        roots,
        kvm,
        kvm_drive,
        flatpak_drive,
    }
}

fn xemu_profile(xbox: &Xbox, flatpak: bool) -> String {
    crate::patch_manager::discover_xemu_profiles(&xbox.roots)
        .profiles
        .into_iter()
        .find(|profile| {
            (profile.installation_type == crate::patch_manager::XemuInstallationType::FlatpakUser)
                == flatpak
        })
        .expect("xemu settings folder discovered")
        .profile_id
}

#[test]
fn a_chosen_xemu_kvm_is_play_s_program_with_its_own_drive_and_eeprom() {
    let _guard = test_guard();
    let mut xbox = xbox();
    set_in_memory_for_test(
        "xemu",
        Some(Choice::Path {
            path: xbox.kvm.clone(),
        }),
    );
    // Exactly as installation_for_play passes the choice to discovery.
    xbox.roots.explicit_executables = crate::emulator_install_choice::chosen_programs("xemu");
    let answer = xemu(&xemu_profile(&xbox, false), &xbox.roots);
    set_in_memory_for_test("xemu", None);
    let facts = exact(answer);
    assert_eq!(facts.program, xbox.kvm);
    assert_eq!(facts.display_name, "xemu-kvm");
    assert_eq!(facts.kind, InstallKind::Native);
    assert!(facts.save_folders.contains(&SaveFolder {
        kind: SaveFolderKind::DriveImage,
        path: xbox.kvm_drive.clone(),
    }));
    assert!(
        facts
            .save_folders
            .iter()
            .any(|folder| folder.kind == SaveFolderKind::Eeprom)
    );
    assert!(
        !facts
            .save_folders
            .iter()
            .any(|folder| folder.path == xbox.flatpak_drive),
        "the Flatpak's drive never belongs to xemu-kvm"
    );
}

/// Without a game, the xemu Play starts is Play's own pick from the roots
/// and remembered profile the caller builds as Play does: the program chosen
/// in Setup is the one copy, with its own drive; a remembered copy that can
/// no longer start is refused in Play's words, never replaced by another.
#[test]
fn a_panel_without_a_game_gets_play_s_own_xemu_pick() {
    let _guard = test_guard();
    let mut xbox = xbox();
    set_in_memory_for_test("xemu", None);
    // As the GUI's xemu_launch_roots builds them for a chosen program.
    xbox.roots.explicit_executables = vec![xbox.kvm.clone()];
    let facts = exact(super::xemu_play_uses(&xbox.roots, None));
    assert_eq!(facts.program, xbox.kvm);
    assert!(facts.save_folders.contains(&SaveFolder {
        kind: SaveFolderKind::DriveImage,
        path: xbox.kvm_drive.clone(),
    }));
    match super::xemu_play_uses(&xbox.roots, Some("not-there")) {
        PlayInstallation::Gone { emulator, what } => {
            assert_eq!(emulator, "xemu");
            assert!(what.contains("cannot be started"), "{what}");
        }
        other => panic!("a remembered copy that cannot start is Gone, not {other:?}"),
    }
}

#[test]
fn the_standard_appimage_link_beside_xemu_kvm_is_never_picked_in_its_place() {
    let _guard = test_guard();
    let xbox = xbox();
    set_in_memory_for_test("xemu", None);
    // With no choice, the native settings folder still binds only to the
    // one regular program: the AppImage is a link and lives in a subfolder.
    let facts = exact(xemu(&xemu_profile(&xbox, false), &xbox.roots));
    assert_eq!(facts.program, xbox.kvm);
}

#[test]
fn the_flatpak_settings_folder_never_answers_with_xemu_kvm_or_its_drive() {
    let _guard = test_guard();
    let xbox = xbox();
    set_in_memory_for_test("xemu", None);
    match xemu(&xemu_profile(&xbox, true), &xbox.roots) {
        // Exact only where this machine has a real flatpak launcher.
        PlayInstallation::Exact(facts) => {
            assert_ne!(facts.program, xbox.kvm);
            assert_eq!(facts.display_name, "xemu, Flatpak");
            assert!(facts.save_folders.contains(&SaveFolder {
                kind: SaveFolderKind::DriveImage,
                path: xbox.flatpak_drive.clone(),
            }));
        }
        PlayInstallation::Gone { .. } => {}
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn a_listed_copy_is_answered_plainly_while_the_chosen_copy_is_missing() {
    let _guard = test_guard();
    let machine = machine(false);
    let native = profile_id(&machine, Pcsx2InstallationType::Native);
    set_in_memory_for_test(
        "PCSX2",
        Some(Choice::Path {
            path: PathBuf::from("/nonexistent/emuwiz-test/pcsx2-qt"),
        }),
    );
    let for_play = pcsx2(&native, &machine.roots);
    let listed = super::listed(|| pcsx2(&native, &machine.roots));
    set_in_memory_for_test("PCSX2", None);
    // Play: the chosen copy is missing, so nothing else starts by itself.
    assert!(
        matches!(for_play, PlayInstallation::Gone { .. }),
        "{for_play:?}"
    );
    // The same copy, listed (to move saves, say): just the facts.
    let facts = exact(listed);
    assert_eq!(facts.program, machine.native);
}

#[test]
fn a_panel_without_a_game_gets_the_one_copy_play_starts_or_is_asked() {
    let _guard = test_guard();
    let machine = machine(true);
    set_in_memory_for_test("PCSX2", None);
    let unchosen = pcsx2_play_uses(&machine.roots);
    set_in_memory_for_test(
        "PCSX2",
        Some(Choice::Path {
            path: machine.native.clone(),
        }),
    );
    let chosen = pcsx2_play_uses(&machine.roots);
    set_in_memory_for_test(
        "PCSX2",
        Some(Choice::Path {
            path: PathBuf::from("/nonexistent/emuwiz-test/pcsx2-qt"),
        }),
    );
    let missing = pcsx2_play_uses(&machine.roots);
    set_in_memory_for_test("PCSX2", None);
    // Two copies, nothing chosen: Play would ask, so the panel does too.
    assert!(
        matches!(unchosen, PlayInstallation::Ambiguous { .. }),
        "{unchosen:?}"
    );
    assert_eq!(exact(chosen).program, machine.native);
    // The chosen copy has gone: no other copy is offered in its place.
    assert!(
        matches!(missing, PlayInstallation::Gone { .. }),
        "{missing:?}"
    );
}

/// Core's answer and the GUI pages build PCSX2's roots with one builder,
/// which adds the EmuWiz-managed AppImage as an explicit program exactly as
/// Play's launch scan does. Nothing is discovered or started here.
#[test]
fn play_s_pcsx2_roots_carry_the_managed_appimage_core_and_pages_share() {
    let managed = PathBuf::from("/nonexistent/emuwiz-test/PCSX2.AppImage");
    let with_managed = pcsx2_play_roots(std::slice::from_ref(&managed)).expect("roots");
    let without = pcsx2_play_roots(&[]).expect("roots");
    assert_eq!(with_managed.explicit_executables, vec![managed]);
    assert!(without.explicit_executables.is_empty());
}
