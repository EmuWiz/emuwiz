//! A copy chosen in Emulator Setup starts with the settings Play would use
//! without a choice. The choice only narrows which programs are offered; it
//! never changes a program's type (`emulator_install_choice::set_by_hand`
//! and `listed_programs`, which every finder that takes the chosen program
//! calls). For each emulator and each kind of copy it can find:
//!
//! * a copy found at a known place (on `PATH`, or an AppImage where that
//!   emulator looks for one) binds without a choice, and once chosen binds
//!   exactly that program and the same settings folder;
//! * a copy in an unusual folder, found only because it was chosen, binds
//!   that program and the emulator's ordinary settings folder.
//!
//! Every root is built on a `TempDir`; `PATH` and `HOME` are never read.
//!
//! Not in the table:
//! * Discovery reads the process `PATH` itself (no override in its roots),
//!   so a test cannot avoid the real `PATH`: mGBA, Cemu, Mesen, SameBoy,
//!   Vita3K, Flycast, Amiberry and FS-UAE. They call the same helpers.
//!   Flycast's AppImage case has its own test in `flycast_local`.
//! * Flatpak copies: the choice of a Flatpak is matched by app id in
//!   `prefer_chosen`/`prefer_chosen_installation` and never typed by these
//!   helpers. Amiberry, Flycast, mGBA, RMG and Azahar Flatpaks are not
//!   startable yet (`FLATPAK_NOT_STARTABLE`); PCSX2's chosen Flatpak is
//!   covered by `pcsx2_local::a_saved_choice_binds_and_plays_only_that_copy_of_two`.
//! * PPSSPP, RPCS3, DuckStation and xemu type a program by location already
//!   and narrow with `prefer_chosen_installation`; xemu deliberately keeps
//!   a chosen program `Explicit` (see `xemu_local`). Azahar has no
//!   installation types.

use std::fs;
use std::path::{Path, PathBuf};

use crate::emulator_install_choice::{Choice, chosen_programs, set_in_memory_for_test, test_guard};

fn program(path: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, b"#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    path.to_path_buf()
}

/// What Play binds: one `(program, settings folder)` per eligible profile.
type Bindings = Vec<(PathBuf, Option<PathBuf>)>;
/// `root` holds `bin` (the only `PATH` folder) and `home`.
type Bound = fn(&Path, Vec<PathBuf>) -> Bindings;

fn vice(root: &Path, explicit: Vec<PathBuf>) -> Bindings {
    let roots = super::vice_local::ViceProfileDiscoveryRoots {
        explicit_executables: explicit,
        path_env: Some(root.join("bin").into_os_string()),
        ..Default::default()
    };
    super::vice_local::discover_vice_profiles(&roots)
        .profiles
        .iter()
        .filter(|profile| profile.eligible)
        .filter_map(|profile| super::vice_local::resolve_vice_native_launch_binding(profile).ok())
        .map(|binding| (binding.executable, None))
        .collect()
}

fn desmume(root: &Path, explicit: Vec<PathBuf>) -> Bindings {
    use crate::launch::desmume_profile::{
        DesmumeProfileDiscoveryRoots, discover_desmume_profiles,
        resolve_desmume_native_launch_binding,
    };
    let roots = DesmumeProfileDiscoveryRoots {
        explicit_executables: explicit,
        path_env: Some(root.join("bin").into_os_string()),
        ..Default::default()
    };
    discover_desmume_profiles(&roots)
        .profiles
        .iter()
        .filter(|profile| profile.eligible)
        .filter_map(|profile| resolve_desmume_native_launch_binding(profile).ok())
        .map(|binding| (binding.executable, None))
        .collect()
}

fn rmg(root: &Path, explicit: Vec<PathBuf>) -> Bindings {
    let roots = super::rmg_local::RmgProfileDiscoveryRoots {
        explicit_executables: explicit,
        path_env: Some(root.join("bin").into_os_string()),
        ..Default::default()
    };
    super::rmg_local::discover_rmg_profiles(&roots)
        .profiles
        .iter()
        .filter(|profile| profile.eligible)
        .filter_map(|profile| super::rmg_local::resolve_rmg_native_launch_binding(profile).ok())
        .map(|binding| (binding.executable, None))
        .collect()
}

fn stella(root: &Path, explicit: Vec<PathBuf>) -> Bindings {
    let roots = super::stella_local::StellaProfileDiscoveryRoots {
        explicit_executables: explicit,
        path_env: Some(root.join("bin").into_os_string()),
        ..Default::default()
    };
    super::stella_local::discover_stella_profiles(&roots)
        .profiles
        .iter()
        .filter(|profile| profile.eligible)
        .filter_map(|profile| {
            super::stella_local::resolve_stella_native_launch_binding(profile).ok()
        })
        .map(|binding| (binding.executable, None))
        .collect()
}

fn openmsx(root: &Path, explicit: Vec<PathBuf>) -> Bindings {
    let roots = super::openmsx_local::OpenMsxProfileDiscoveryRoots {
        explicit_executables: explicit,
        path_env: Some(root.join("bin").into_os_string()),
    };
    super::openmsx_local::discover_openmsx_profiles(&roots)
        .profiles
        .into_iter()
        .filter(|profile| profile.eligible)
        .map(|profile| (profile.executable.path, None))
        .collect()
}

fn snes9x(root: &Path, explicit: Vec<PathBuf>) -> Bindings {
    let roots = super::snes9x_local::Snes9xProfileDiscoveryRoots {
        explicit_executables: explicit,
        path_override: Some(root.join("bin").into_os_string()),
        ..Default::default()
    };
    super::snes9x_local::discover_snes9x_profiles(&roots)
        .profiles
        .iter()
        .filter(|profile| profile.eligible)
        .filter_map(|profile| {
            super::snes9x_local::resolve_snes9x_native_launch_binding(profile).ok()
        })
        .map(|binding| (binding.executable, None))
        .collect()
}

/// Hatari binds a profile's single executable candidate (see
/// `assess_hatari_readiness`).
fn hatari(root: &Path, explicit: Vec<PathBuf>) -> Bindings {
    let home = root.join("home");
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
        path_override: Some(vec![root.join("bin")]),
    };
    super::hatari_local::discover_hatari_profiles(&roots)
        .profiles
        .into_iter()
        .filter(|profile| profile.eligible)
        .filter_map(|profile| match profile.executable_candidates.as_slice() {
            [one] => Some((one.path.clone(), Some(profile.config_path.clone()))),
            _ => None,
        })
        .collect()
}

fn melonds(root: &Path, explicit: Vec<PathBuf>) -> Bindings {
    let home = root.join("home");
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
        path_override: Some(vec![root.join("bin")]),
    };
    super::melonds_local::discover_melonds_profiles(&roots)
        .profiles
        .iter()
        .filter(|profile| profile.eligible)
        .filter_map(|profile| {
            super::melonds_local::resolve_melonds_native_launch_binding(profile)
                .ok()
                .map(|binding| (binding.executable, Some(profile.configuration_path.clone())))
        })
        .collect()
}

fn pcsx2(root: &Path, explicit: Vec<PathBuf>) -> Bindings {
    let home = root.join("home");
    fs::create_dir_all(home.join(".config/PCSX2/inis")).unwrap();
    let roots = super::pcsx2_local::Pcsx2ProfileDiscoveryRoots {
        xdg_config_home: home.join(".config"),
        xdg_data_home: home.join(".local/share"),
        documents_home: home.join("Documents"),
        home,
        flatpak_system_root: root.join("system-flatpak"),
        appimage_directory: None,
        portable_configuration_roots: Vec::new(),
        explicit_executables: explicit,
        path_override: Some(vec![root.join("bin")]),
    };
    super::pcsx2_local::discover_pcsx2_profiles(&roots)
        .unwrap()
        .profiles
        .iter()
        .filter(|profile| profile.eligible)
        .filter_map(|profile| {
            super::pcsx2_local::resolve_pcsx2_native_launch_binding(profile, &roots)
                .ok()
                .map(|binding| (binding.executable, Some(profile.configuration_path.clone())))
        })
        .collect()
}

/// One emulator: its choice id, its program's name on `PATH`, the name of
/// an AppImage it finds in `~/Applications` (if it looks there), what Play
/// binds, and its ordinary settings folder under `root`.
struct Row {
    id: &'static str,
    name: &'static str,
    appimage: Option<&'static str>,
    bound: Bound,
    settings: fn(&Path) -> Option<PathBuf>,
}

fn none(_: &Path) -> Option<PathBuf> {
    None
}

const ROWS: &[Row] = &[
    Row {
        id: "VICE",
        name: "x64sc",
        appimage: None,
        bound: vice,
        settings: none,
    },
    Row {
        id: "DeSmuME",
        name: "desmume",
        appimage: None,
        bound: desmume,
        settings: none,
    },
    Row {
        id: "RMG",
        name: "RMG",
        appimage: None,
        bound: rmg,
        settings: none,
    },
    Row {
        id: "Stella",
        name: "stella",
        appimage: None,
        bound: stella,
        settings: none,
    },
    Row {
        id: "openMSX",
        name: "openmsx",
        appimage: None,
        bound: openmsx,
        settings: none,
    },
    Row {
        id: "Snes9x",
        name: "snes9x",
        appimage: None,
        bound: snes9x,
        settings: none,
    },
    Row {
        id: "Hatari",
        name: "hatari",
        appimage: None,
        bound: hatari,
        settings: |root| Some(root.join("home/.config/hatari/hatari.cfg")),
    },
    Row {
        id: "melonDS",
        name: "melonDS",
        appimage: Some("melonDS-x86_64.AppImage"),
        bound: melonds,
        settings: |root| Some(root.join("home/.config/melonDS")),
    },
    Row {
        id: "PCSX2",
        name: "pcsx2-qt",
        appimage: Some("pcsx2-v2.2.0-linux-appimage-x64-Qt.AppImage"),
        bound: pcsx2,
        settings: |root| Some(root.join("home/.config/PCSX2")),
    },
];

#[derive(Clone, Copy, Debug)]
enum Kind {
    OnPath,
    AppImage,
    UnusualFolder,
}

#[test]
fn a_chosen_copy_binds_that_copy_and_its_ordinary_settings_folder() {
    let _guard = test_guard();
    for row in ROWS {
        for kind in [Kind::OnPath, Kind::AppImage, Kind::UnusualFolder] {
            let dir = tempfile::TempDir::new().unwrap();
            let root = dir.path();
            fs::create_dir_all(root.join("bin")).unwrap();
            let exe = match (kind, row.appimage) {
                (Kind::OnPath, _) => program(&root.join("bin").join(row.name)),
                (Kind::AppImage, Some(name)) => program(&root.join("home/Applications").join(name)),
                (Kind::AppImage, None) => continue,
                (Kind::UnusualFolder, _) => program(&root.join("somewhere/unusual").join(row.name)),
            };
            let expected = vec![(exe.clone(), (row.settings)(root))];
            set_in_memory_for_test(row.id, None);
            let unchosen = (row.bound)(root, chosen_programs(row.id));
            set_in_memory_for_test(row.id, Some(Choice::Path { path: exe.clone() }));
            // Exactly what `from_environment` puts in the explicit list.
            let chosen = (row.bound)(root, chosen_programs(row.id));
            set_in_memory_for_test(row.id, None);
            match kind {
                Kind::UnusualFolder => {
                    assert!(unchosen.is_empty(), "{} {kind:?}: {unchosen:?}", row.id);
                }
                Kind::OnPath | Kind::AppImage => {
                    assert_eq!(unchosen, expected, "{} {kind:?} without a choice", row.id);
                }
            }
            assert_eq!(chosen, expected, "{} {kind:?} once chosen", row.id);
        }
    }
}

/// The helper itself: only a program set by hand is typed as such; the
/// chosen one keeps its found pair, or takes the ordinary type.
#[test]
fn the_choice_never_changes_a_programs_type() {
    use crate::emulator_install_choice::{listed_programs, set_by_hand};
    let _guard = test_guard();
    let chosen = PathBuf::from("/nonexistent-emuwiz/chosen");
    let by_hand = PathBuf::from("/nonexistent-emuwiz/override");
    let on_path = PathBuf::from("/nonexistent-emuwiz/bin/emu");
    let explicit = vec![chosen.clone(), by_hand.clone(), on_path.clone()];
    let found = vec![(on_path.clone(), "native")];
    set_in_memory_for_test(
        "Stella",
        Some(Choice::Path {
            path: chosen.clone(),
        }),
    );
    let unusual = listed_programs("Stella", &explicit, &found, "explicit", "native");
    let hand = set_by_hand("Stella", &by_hand, &explicit);
    let picked = set_by_hand("Stella", &chosen, &explicit);
    set_in_memory_for_test(
        "Stella",
        Some(Choice::Path {
            path: on_path.clone(),
        }),
    );
    let found_anyway = listed_programs("Stella", &explicit, &found, "explicit", "native");
    set_in_memory_for_test("Stella", None);
    assert!(hand);
    assert!(!picked);
    assert_eq!(
        unusual,
        vec![
            (chosen.clone(), "native"),
            (by_hand.clone(), "explicit"),
            (on_path.clone(), "explicit"),
        ]
    );
    assert_eq!(
        found_anyway,
        vec![(chosen, "explicit"), (by_hand, "explicit")]
    );
}

/// An AppImage renamed since it was chosen, with a link left under its old
/// name: the choice still means that program, for every emulator.
#[test]
fn a_chosen_link_binds_the_program_it_leads_to() {
    use std::os::unix::fs::PermissionsExt;
    let _guard = test_guard();
    for row in ROWS {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("bin")).unwrap();
        let real = program(&root.join("somewhere/unusual").join(row.name));
        // The chosen link's folder also keeps another program, never taken.
        program(&root.join("bin/other-program"));
        let link = root.join("somewhere/unusual/renamed-since");
        std::os::unix::fs::symlink(row.name, &link).unwrap();
        set_in_memory_for_test(row.id, Some(Choice::Path { path: link }));
        let chosen = (row.bound)(root, chosen_programs(row.id));
        // A program everyone may change is not followed to.
        fs::set_permissions(&real, fs::Permissions::from_mode(0o757)).unwrap();
        let unsafe_target = (row.bound)(root, chosen_programs(row.id));
        set_in_memory_for_test(row.id, None);
        let real = fs::canonicalize(&real).unwrap();
        assert_eq!(chosen, vec![(real, (row.settings)(root))], "{}", row.id);
        assert!(unsafe_target.is_empty(), "{}: {unsafe_target:?}", row.id);
    }
}
