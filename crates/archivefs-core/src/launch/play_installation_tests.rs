//! PCSX2 cases of the shared answer: saved program, saved Flatpak beside a
//! native copy, saved copy gone, profile gone. No program is ever started.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

use super::*;
use crate::emulator_install_choice::{Choice, set_in_memory_for_test, test_guard};
use crate::patch_manager::{
    Pcsx2InstallationType, Pcsx2ProfileDiscoveryRoots, discover_pcsx2_profiles,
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
        PlayInstallation::Exact(facts) => facts,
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
    assert!(facts.notes.is_empty(), "{:?}", facts.notes);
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
    assert!(facts.notes.is_empty(), "{:?}", facts.notes);
    // With the Flatpak chosen, the native settings folder no longer has a
    // program Play would start, so no panel may write there for Play.
    assert!(
        matches!(native, PlayInstallation::Gone { .. }),
        "{native:?}"
    );
}

#[test]
fn a_saved_copy_that_has_gone_answers_with_the_copy_play_starts_and_says_so() {
    let _guard = test_guard();
    let machine = machine(false);
    set_in_memory_for_test(
        "PCSX2",
        Some(Choice::Path {
            path: PathBuf::from("/nonexistent/emuwiz-test/pcsx2-qt"),
        }),
    );
    let answer = pcsx2(
        &profile_id(&machine, Pcsx2InstallationType::Native),
        &machine.roots,
    );
    set_in_memory_for_test("PCSX2", None);
    let facts = exact(answer);
    assert_eq!(facts.program, machine.native);
    assert_eq!(
        facts.notes,
        vec![PlayNote::SavedChoiceMissing {
            saved: "/nonexistent/emuwiz-test/pcsx2-qt".into()
        }]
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
