//! A copy chosen in Emulator Setup still starts: for every emulator whose
//! discovery takes the chosen program (`from_environment` fills its explicit
//! program list from `emulator_install_choice::chosen_programs`), the program
//! Play binds without a choice is exactly the program it binds once that same
//! program is chosen. Flycast typed the chosen program `Explicit`, which no
//! profile is, and choosing a working copy made it unstartable; VICE and
//! DeSmuME offered the chosen program twice (a Native and an Explicit
//! profile), so Play saw two eligible profiles and would not pick one.
//!
//! Every root is built on a `TempDir`; `PATH` and `HOME` are never read.
//!
//! Not in the table, because their discovery reads the process `PATH`
//! itself (no override in their roots): mGBA, Cemu, Mesen, SameBoy, Vita3K,
//! Amiberry and FS-UAE. They were checked by reading: mGBA, Cemu, SameBoy and
//! Vita3K keep the Native entry for a chosen `PATH` copy (it sorts before the
//! `Explicit` one and their profiles filter by type), Mesen and Amiberry do
//! not bind by type, and FS-UAE's binding rule is tested directly below.
//! Flycast has its own test in `flycast_local`. xemu's Native profile already
//! accepts an `Explicit` program.

use std::fs;
use std::path::{Path, PathBuf};

use crate::emulator_install_choice::{Choice, chosen_programs, set_in_memory_for_test, test_guard};

fn program(dir: &Path, name: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    fs::create_dir_all(dir).unwrap();
    let path = dir.join(name);
    fs::write(&path, b"#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// The programs Play can bind, one per eligible profile, for one emulator.
type Bound = fn(&Path, Vec<PathBuf>) -> Vec<PathBuf>;

fn vice(bin: &Path, explicit: Vec<PathBuf>) -> Vec<PathBuf> {
    let roots = super::vice_local::ViceProfileDiscoveryRoots {
        explicit_executables: explicit,
        path_env: Some(bin.as_os_str().to_owned()),
        ..Default::default()
    };
    super::vice_local::discover_vice_profiles(&roots)
        .profiles
        .iter()
        .filter(|profile| profile.eligible)
        .filter_map(|profile| super::vice_local::resolve_vice_native_launch_binding(profile).ok())
        .map(|binding| binding.executable)
        .collect()
}

fn desmume(bin: &Path, explicit: Vec<PathBuf>) -> Vec<PathBuf> {
    use crate::launch::desmume_profile::{
        DesmumeProfileDiscoveryRoots, discover_desmume_profiles,
        resolve_desmume_native_launch_binding,
    };
    let roots = DesmumeProfileDiscoveryRoots {
        explicit_executables: explicit,
        path_env: Some(bin.as_os_str().to_owned()),
        ..Default::default()
    };
    discover_desmume_profiles(&roots)
        .profiles
        .iter()
        .filter(|profile| profile.eligible)
        .filter_map(|profile| resolve_desmume_native_launch_binding(profile).ok())
        .map(|binding| binding.executable)
        .collect()
}

fn rmg(bin: &Path, explicit: Vec<PathBuf>) -> Vec<PathBuf> {
    let roots = super::rmg_local::RmgProfileDiscoveryRoots {
        explicit_executables: explicit,
        path_env: Some(bin.as_os_str().to_owned()),
        ..Default::default()
    };
    super::rmg_local::discover_rmg_profiles(&roots)
        .profiles
        .iter()
        .filter(|profile| profile.eligible)
        .filter_map(|profile| super::rmg_local::resolve_rmg_native_launch_binding(profile).ok())
        .map(|binding| binding.executable)
        .collect()
}

fn stella(bin: &Path, explicit: Vec<PathBuf>) -> Vec<PathBuf> {
    let roots = super::stella_local::StellaProfileDiscoveryRoots {
        explicit_executables: explicit,
        path_env: Some(bin.as_os_str().to_owned()),
        ..Default::default()
    };
    super::stella_local::discover_stella_profiles(&roots)
        .profiles
        .iter()
        .filter(|profile| profile.eligible)
        .filter_map(|profile| {
            super::stella_local::resolve_stella_native_launch_binding(profile).ok()
        })
        .map(|binding| binding.executable)
        .collect()
}

fn openmsx(bin: &Path, explicit: Vec<PathBuf>) -> Vec<PathBuf> {
    let roots = super::openmsx_local::OpenMsxProfileDiscoveryRoots {
        explicit_executables: explicit,
        path_env: Some(bin.as_os_str().to_owned()),
    };
    super::openmsx_local::discover_openmsx_profiles(&roots)
        .profiles
        .into_iter()
        .filter(|profile| profile.eligible)
        .map(|profile| profile.executable.path)
        .collect()
}

fn snes9x(bin: &Path, explicit: Vec<PathBuf>) -> Vec<PathBuf> {
    let roots = super::snes9x_local::Snes9xProfileDiscoveryRoots {
        explicit_executables: explicit,
        path_override: Some(bin.as_os_str().to_owned()),
        ..Default::default()
    };
    super::snes9x_local::discover_snes9x_profiles(&roots)
        .profiles
        .iter()
        .filter(|profile| profile.eligible)
        .filter_map(|profile| {
            super::snes9x_local::resolve_snes9x_native_launch_binding(profile).ok()
        })
        .map(|binding| binding.executable)
        .collect()
}

/// Hatari binds a profile's single executable candidate (see
/// `assess_hatari_readiness`).
fn hatari(bin: &Path, explicit: Vec<PathBuf>) -> Vec<PathBuf> {
    let home = bin.parent().unwrap().join("home");
    let config = home.join(".config");
    fs::create_dir_all(config.join("hatari")).unwrap();
    fs::write(
        config.join("hatari/hatari.cfg"),
        "[System]\nnModelType = 0\n",
    )
    .unwrap();
    let roots = super::hatari_local::HatariProfileDiscoveryRoots {
        xdg_data_home: home.join(".local/share"),
        home,
        xdg_config_home: config,
        explicit_config_roots: Vec::new(),
        portable_config_roots: Vec::new(),
        explicit_executables: explicit,
        known_version_outputs: Default::default(),
        appimage_directory: None,
        path_override: Some(vec![bin.to_path_buf()]),
    };
    super::hatari_local::discover_hatari_profiles(&roots)
        .profiles
        .into_iter()
        .filter(|profile| profile.eligible)
        .filter_map(|profile| match profile.executable_candidates.as_slice() {
            [one] => Some(one.path.clone()),
            _ => None,
        })
        .collect()
}

fn melonds(bin: &Path, explicit: Vec<PathBuf>) -> Vec<PathBuf> {
    let home = bin.parent().unwrap().join("home");
    let config = home.join(".config");
    fs::create_dir_all(config.join("melonDS")).unwrap();
    fs::write(config.join("melonDS/melonDS.toml"), "").unwrap();
    let roots = super::melonds_local::MelonDsProfileDiscoveryRoots {
        xdg_data_home: home.join(".local/share"),
        home,
        xdg_config_home: config,
        explicit_configuration_roots: Vec::new(),
        portable_configuration_roots: Vec::new(),
        explicit_executables: explicit,
        known_version_outputs: Default::default(),
        appimage_directory: None,
        path_override: Some(vec![bin.to_path_buf()]),
    };
    super::melonds_local::discover_melonds_profiles(&roots)
        .profiles
        .iter()
        .filter(|profile| profile.eligible)
        .filter_map(|profile| {
            super::melonds_local::resolve_melonds_native_launch_binding(profile).ok()
        })
        .map(|binding| binding.executable)
        .collect()
}

/// `(choice id, program name on PATH, what Play binds)`.
const TABLE: &[(&str, &str, Bound)] = &[
    ("VICE", "x64sc", vice),
    ("DeSmuME", "desmume", desmume),
    ("RMG", "RMG", rmg),
    ("Stella", "stella", stella),
    ("openMSX", "openmsx", openmsx),
    ("Snes9x", "snes9x", snes9x),
    ("Hatari", "hatari", hatari),
    ("melonDS", "melonDS", melonds),
];

#[test]
fn a_chosen_path_copy_binds_the_same_program_it_bound_unchosen() {
    let _guard = test_guard();
    for (id, name, bound) in TABLE {
        let dir = tempfile::TempDir::new().unwrap();
        let bin = dir.path().join("bin");
        let exe = program(&bin, name);
        set_in_memory_for_test(id, None);
        let unchosen = bound(&bin, chosen_programs(id));
        set_in_memory_for_test(id, Some(Choice::Path { path: exe.clone() }));
        // Exactly what `from_environment` puts in the explicit list.
        let chosen = bound(&bin, chosen_programs(id));
        set_in_memory_for_test(id, None);
        assert_eq!(unchosen, vec![exe.clone()], "{id} without a choice");
        assert_eq!(chosen, vec![exe], "{id} with that copy chosen");
    }
}

/// FS-UAE's discovery types the chosen program `Explicit`; its ordinary
/// (Native) settings profile refused every `Explicit` program, so choosing
/// the FS-UAE on `PATH` left nothing to start.
#[test]
fn a_chosen_fs_uae_binds_the_native_profile() {
    use crate::patch_manager::{
        AmigaEmulatorKind, AmigaExecutable, AmigaInstallationType, AmigaProfile, AmigaProfileScope,
    };
    let dir = tempfile::TempDir::new().unwrap();
    let exe = program(&dir.path().join("bin"), "fs-uae");
    let profile = AmigaProfile {
        profile_id: "fsuae-chosen".into(),
        emulator: AmigaEmulatorKind::FsUae,
        installation_type: AmigaInstallationType::Native,
        scope: AmigaProfileScope::User,
        configuration_root: dir.path().join("fs-uae"),
        global_config_path: None,
        profile_paths: Vec::new(),
        executable_candidates: vec![AmigaExecutable {
            path: exe.clone(),
            installation_type: AmigaInstallationType::Explicit,
            version: None,
        }],
        eligible: true,
        warnings: Vec::new(),
    };
    assert_eq!(
        crate::launch::resolve_fsuae_native_launch_binding(&profile)
            .unwrap()
            .executable,
        exe
    );
}
