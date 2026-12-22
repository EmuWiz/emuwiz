//! With two installations of an emulator present, the one chosen in Emulator
//! Setup is the program in the final launch command. Each test goes through
//! the adapter's own discovery, binding resolution and command builder; no
//! emulator is started.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

use super::openmsx_command::build_openmsx_command_plan;
use super::planning::{
    CandidatePreference, LaunchContainerKind, LaunchContentKind, LaunchContentRef, LaunchTarget,
    ResolvedIdentity,
};
use super::readiness::{FirmwareReadiness, LaunchReadiness};
use super::*;
use crate::emulator_install_choice::{Choice, set_in_memory_for_test, test_guard};
use crate::gb_header_evidence::{GbColorSupport, GbHeaderFact};
use crate::patch_manager::*;

/// Two executable files with the given name, in different folders.
fn two_programs(directory: &TempDir, name: &str) -> [PathBuf; 2] {
    ["first", "second"].map(|folder| {
        let folder = directory.path().join(folder);
        fs::create_dir_all(&folder).unwrap();
        let program = folder.join(name);
        fs::write(&program, b"#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        }
        program
    })
}

fn choose(emulator: &str, program: Option<&Path>) {
    set_in_memory_for_test(
        emulator,
        program.map(|path| Choice::Path {
            path: path.to_path_buf(),
        }),
    );
}

fn identity(platform: &str) -> CanonicalIdentityStatus {
    CanonicalIdentityStatus::Resolved(ResolvedIdentity {
        platform_id: platform.into(),
        game_key: "key".into(),
    })
}

fn candidate(adapter_id: &'static str, profile_id: &str, content: &str) -> LaunchCandidate {
    LaunchCandidate {
        target: LaunchTarget::Standalone {
            adapter_id,
            profile_id: profile_id.into(),
            profile_path: None,
        },
        content: LaunchContentRef {
            kind: Some(LaunchContentKind::Cartridge),
            container: Some(LaunchContainerKind::PlainFile),
            resolved_path: Some(content.into()),
            requires_mount: false,
            provenance: "test".into(),
        },
        firmware: FirmwareReadiness::NotRequired,
        blockers: vec![],
        warnings: vec![],
        readiness: LaunchReadiness::Ready,
        preference: CandidatePreference::SoleEligible,
    }
}

#[test]
fn mgba_final_command_runs_the_chosen_program() {
    let _guard = test_guard();
    let directory = tempfile::tempdir().unwrap();
    let programs = two_programs(&directory, "mgba");
    let config = directory.path().join("config");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("config.ini"), b"[mGBA]\n").unwrap();
    let roots = MgbaProfileDiscoveryRoots {
        home: directory.path().into(),
        xdg_config_home: directory.path().join("none"),
        explicit_configuration_roots: vec![config.clone()],
        portable_configuration_roots: vec![],
        explicit_executables: programs.to_vec(),
        known_version_outputs: BTreeMap::new(),
    };
    for chosen in &programs {
        choose("mGBA", Some(chosen));
        let profile = discover_mgba_profiles(&roots).profiles.remove(0);
        let plan = build_mgba_command_plan(
            &identity("Game Boy Advance"),
            &candidate("mgba", &profile.profile_id, "/games/a.gba"),
            &resolve_mgba_native_launch_binding(&profile),
        );
        assert_eq!(&plan.command.expect("command").executable, chosen);
    }
    choose("mGBA", None);
}

#[test]
fn mesen_final_command_runs_the_chosen_program() {
    let _guard = test_guard();
    let directory = tempfile::tempdir().unwrap();
    let programs = two_programs(&directory, "Mesen");
    // Mesen reads the default settings folder unless a program has its own.
    let config = directory.path().join("config");
    fs::create_dir_all(config.join("Mesen2")).unwrap();
    fs::write(config.join("Mesen2/settings.json"), b"{}").unwrap();
    let roots = MesenProfileDiscoveryRoots {
        home: directory.path().into(),
        xdg_config_home: config,
        explicit_configuration_roots: vec![],
        explicit_executables: programs.to_vec(),
        known_version_outputs: BTreeMap::new(),
    };
    for chosen in &programs {
        choose("Mesen", Some(chosen));
        let profile = discover_mesen_profiles(&roots)
            .profiles
            .into_iter()
            .find(|profile| resolve_mesen_native_launch_binding(profile).is_ok())
            .expect("a launchable profile");
        let plan = build_mesen_command_plan(
            &identity("NES"),
            &candidate("mesen", &profile.profile_id, "/games/a.nes"),
            &resolve_mesen_native_launch_binding(&profile),
        );
        let command = plan.command.expect("command");
        assert_eq!(&command.executable, chosen);
    }
    choose("Mesen", None);
}

#[test]
fn vice_final_command_runs_the_chosen_program() {
    let _guard = test_guard();
    let directory = tempfile::tempdir().unwrap();
    let programs = two_programs(&directory, "x64sc");
    let mut roots = ViceProfileDiscoveryRoots::from_environment();
    roots.path_env = None;
    roots.explicit_executables = programs.to_vec();
    for chosen in &programs {
        choose("VICE", Some(chosen));
        let profile = discover_vice_profiles(&roots).profiles.remove(0);
        let plan = build_vice_command_plan(
            &identity("Commodore 64"),
            &candidate("vice", &profile.profile_id, "/games/a.d64"),
            &resolve_vice_native_launch_binding(&profile),
        );
        assert_eq!(&plan.command.expect("command").executable, chosen);
    }
    choose("VICE", None);
}

#[test]
fn desmume_final_command_runs_the_chosen_program() {
    let _guard = test_guard();
    let directory = tempfile::tempdir().unwrap();
    let programs = two_programs(&directory, "desmume");
    let mut roots = DesmumeProfileDiscoveryRoots::from_environment();
    roots.path_env = None;
    roots.explicit_executables = programs.to_vec();
    for chosen in &programs {
        choose("DeSmuME", Some(chosen));
        let profile = discover_desmume_profiles(&roots).profiles.remove(0);
        let plan = build_desmume_command_plan(
            &identity("Nintendo DS"),
            &candidate("desmume", &profile.profile_id, "/games/a.nds"),
            &resolve_desmume_native_launch_binding(&profile),
        );
        assert_eq!(&plan.command.expect("command").executable, chosen);
    }
    choose("DeSmuME", None);
}

#[test]
fn snes9x_final_command_runs_the_chosen_program() {
    let _guard = test_guard();
    let directory = tempfile::tempdir().unwrap();
    let programs = two_programs(&directory, "snes9x");
    let mut roots = Snes9xProfileDiscoveryRoots::from_environment();
    roots.path_override = Some(std::ffi::OsString::new());
    roots.explicit_executables = programs.to_vec();
    for chosen in &programs {
        choose("Snes9x", Some(chosen));
        let profile = discover_snes9x_profiles(&roots).profiles.remove(0);
        let plan = build_snes9x_command_plan(
            &identity("SNES"),
            &candidate("snes9x", &profile.profile_id, "/games/a.sfc"),
            &resolve_snes9x_native_launch_binding(&profile),
        );
        assert_eq!(&plan.command.expect("command").executable, chosen);
    }
    choose("Snes9x", None);
}

#[test]
fn stella_final_command_runs_the_chosen_program() {
    let _guard = test_guard();
    let directory = tempfile::tempdir().unwrap();
    let programs = two_programs(&directory, "stella");
    for chosen in &programs {
        choose("Stella", Some(chosen));
        let mut roots = StellaProfileDiscoveryRoots::from_environment();
        roots.path_env = None;
        let profile = discover_stella_profiles(&roots).profiles.remove(0);
        let plan = build_stella_command_plan(
            &identity("Atari2600"),
            &candidate("stella", &profile.profile_id, "/games/a.a26"),
            &resolve_stella_native_launch_binding(&profile),
        );
        assert_eq!(&plan.command.expect("command").executable, chosen);
    }
    choose("Stella", None);
}

#[test]
fn rmg_final_command_runs_the_chosen_program() {
    let _guard = test_guard();
    let directory = tempfile::tempdir().unwrap();
    let programs = two_programs(&directory, "RMG");
    for chosen in &programs {
        choose("RMG", Some(chosen));
        let mut roots = RmgProfileDiscoveryRoots::from_environment();
        roots.path_env = None;
        let profile = discover_rmg_profiles(&roots).profiles.remove(0);
        let plan = build_rmg_command_plan(
            &identity("N64"),
            &candidate("rmg", &profile.profile_id, "/games/a.z64"),
            &resolve_rmg_native_launch_binding(&profile),
        );
        assert_eq!(&plan.command.expect("command").executable, chosen);
    }
    choose("RMG", None);
}

#[test]
fn melonds_final_command_runs_the_chosen_program() {
    let _guard = test_guard();
    let directory = tempfile::tempdir().unwrap();
    let programs = two_programs(&directory, "melonDS");
    let config = directory.path().join("profile");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("melonDS.toml"), "Emu.DirectBoot = true\n").unwrap();
    let mut roots = MelonDsProfileDiscoveryRoots::from_environment().unwrap();
    roots.explicit_configuration_roots = vec![config.clone()];
    roots.explicit_executables = programs.to_vec();
    for chosen in &programs {
        choose("melonDS", Some(chosen));
        let profile = discover_melonds_profiles(&roots)
            .profiles
            .into_iter()
            .find(|profile| profile.configuration_path == config)
            .expect("the explicit profile");
        let plan = build_melonds_command_plan(
            &identity("Nintendo DS"),
            Some("key"),
            &candidate("melonds", &profile.profile_id, "/games/a.nds"),
            &resolve_melonds_native_launch_binding(&profile),
        );
        let command = plan.command.expect("command");
        assert_eq!(&command.executable, chosen);
    }
    choose("melonDS", None);
}

#[test]
fn flycast_final_command_runs_the_chosen_program() {
    let _guard = test_guard();
    let directory = tempfile::tempdir().unwrap();
    let programs = two_programs(&directory, "Flycast.AppImage");
    let config = directory.path().join("profile");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("emu.cfg"), "[config]\n").unwrap();
    let mut roots = FlycastProfileDiscoveryRoots::from_environment().unwrap();
    roots.explicit_configuration_roots = vec![config.clone()];
    roots.explicit_executables = programs.to_vec();
    for chosen in &programs {
        choose("Flycast", Some(chosen));
        let profile = discover_flycast_profiles(&roots)
            .profiles
            .into_iter()
            .find(|profile| profile.configuration_path == config)
            .expect("the explicit profile");
        let plan = build_flycast_command_plan(
            &identity("Dreamcast"),
            Some("key"),
            &candidate("flycast", &profile.profile_id, "/games/a.gdi"),
            &resolve_flycast_native_launch_binding(&profile),
        );
        let command = plan.command.expect("command");
        assert_eq!(&command.executable, chosen);
    }
    choose("Flycast", None);
}

#[test]
fn cemu_final_command_runs_the_chosen_program() {
    let _guard = test_guard();
    let directory = tempfile::tempdir().unwrap();
    let programs = two_programs(&directory, "Cemu");
    let config = directory.path().join("profile");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("settings.xml"), b"<content></content>").unwrap();
    let mut roots = CemuProfileDiscoveryRoots::from_environment().unwrap();
    roots.explicit_configuration_roots = vec![config.clone()];
    roots.explicit_executables = programs.to_vec();
    let title = PathBuf::from("/games/Title");
    let layout = Ok(CemuExtractedLayout {
        root: title.clone(),
        code_dir: title.join("code"),
        content_dir: title.join("content"),
        meta_dir: title.join("meta"),
        rpx_path: title.join("code/game.rpx"),
        meta_xml_path: None,
    });
    for chosen in &programs {
        choose("Cemu", Some(chosen));
        let profile = discover_cemu_profiles(&roots)
            .profiles
            .into_iter()
            .find(|profile| profile.configuration_path == config)
            .expect("the explicit profile");
        let binding = resolve_cemu_native_launch_binding(&profile).expect("binding");
        let plan = build_cemu_command_plan(
            &CemuLaunchRequest {
                executable: binding.executable,
                profile_id: profile.profile_id.clone(),
                platform_id: CEMU_SUPPORTED_PLATFORM_ID.into(),
                selected_content: title.clone(),
                content_form: CemuContentForm::ExtractedTitle,
                title_identity: Some(CemuTitleIdentity {
                    title_id: Some("00050000101010ED".into()),
                    product_code: Some("WUP-P-ARAE".into()),
                    company_code: Some("01".into()),
                    title_version: Some("16".into()),
                }),
                keys_evidence: CemuKeysEvidence {
                    path: None,
                    state: CemuKeysState::NotConfigured,
                },
                mlc_evidence: CemuMlcEvidence {
                    path: Some(directory.path().join("mlc")),
                    state: CemuMlcState::Present,
                },
                readiness: CemuReadiness::Ready,
            },
            &layout,
        );
        assert_eq!(&plan.command.expect("command").executable, chosen);
    }
    choose("Cemu", None);
}

#[test]
fn sameboy_final_command_runs_the_chosen_program() {
    let _guard = test_guard();
    let directory = tempfile::tempdir().unwrap();
    let programs = two_programs(&directory, "sameboy");
    let config = directory.path().join("profile");
    fs::create_dir_all(&config).unwrap();
    let mut roots = SameBoyProfileDiscoveryRoots::from_environment().unwrap();
    roots.explicit_configuration_roots = vec![config.clone()];
    roots.explicit_executables = programs.to_vec();
    for chosen in &programs {
        choose("SameBoy", Some(chosen));
        let profile = discover_sameboy_profiles(&roots)
            .profiles
            .into_iter()
            .find(|profile| profile.configuration_path == config)
            .expect("the explicit profile");
        let binding = resolve_sameboy_native_launch_binding(&profile).expect("binding");
        let plan = build_sameboy_command_plan(&SameBoyLaunchRequest {
            executable: binding.executable,
            profile_id: profile.profile_id.clone(),
            platform_id: "Game Boy".into(),
            selected_content: "/games/a.gb".into(),
            content_form: SameBoyContentForm::Gb,
            rom_header: Some(GbHeaderFact {
                logo_valid: true,
                title: "TEST".into(),
                color_support: GbColorSupport::DmgOnly,
                sgb_enhanced: false,
                cartridge_type: 0,
                rom_size_code: 0,
                ram_size_code: 0,
                destination_code: 0,
                old_licensee: 0,
                mask_rom_version: 0,
                header_checksum: 0,
                global_checksum: 0,
                header_checksum_valid: true,
            }),
            boot_rom: SameBoyBootRomEvidence {
                directory: None,
                state: SameBoyBootRomState::NotConfigured,
            },
            config: SameBoyConfigInspection {
                path: config.join("prefs.bin"),
                exists: true,
                readable: true,
                oversized: false,
            },
            readiness: SameBoyReadiness::Ready,
        });
        assert_eq!(&plan.command.expect("command").executable, chosen);
    }
    choose("SameBoy", None);
}

#[test]
fn vita3k_final_command_runs_the_chosen_program() {
    let _guard = test_guard();
    let directory = tempfile::tempdir().unwrap();
    let programs = two_programs(&directory, "Vita3K");
    let config = directory.path().join("profile");
    fs::create_dir_all(config.join("ux0/app")).unwrap();
    fs::create_dir_all(config.join("vs0/sys/external")).unwrap();
    let mut roots = Vita3kProfileDiscoveryRoots::from_environment().unwrap();
    roots.explicit_configuration_roots = vec![config.clone()];
    roots.explicit_executables = programs.to_vec();
    for chosen in &programs {
        choose("Vita3K", Some(chosen));
        let profile = discover_vita3k_profiles(&roots)
            .profiles
            .into_iter()
            .find(|profile| profile.vita_fs_path == config.join("ux0"))
            .expect("the explicit profile");
        let plan = build_vita3k_command_plan(
            &identity(VITA3K_SUPPORTED_PLATFORM_ID),
            Some("PCSF00001"),
            &candidate("vita3k", &profile.profile_id, "/vita/ux0/app/PCSF00001"),
            &resolve_vita3k_native_launch_binding(&profile),
        );
        assert_eq!(&plan.command.expect("command").executable, chosen);
    }
    choose("Vita3K", None);
}

#[test]
fn openmsx_final_command_runs_the_chosen_program() {
    let _guard = test_guard();
    let directory = tempfile::tempdir().unwrap();
    let programs = two_programs(&directory, "openmsx");
    let mut roots = OpenMsxProfileDiscoveryRoots::from_environment();
    roots.path_env = None;
    roots.explicit_executables = programs.to_vec();
    for chosen in &programs {
        choose("openMSX", Some(chosen));
        let profile = discover_openmsx_profiles(&roots).profiles.remove(0);
        let mut offered = candidate("openmsx", &profile.profile_id, "/games/a.mx1");
        offered.target = LaunchTarget::Standalone {
            adapter_id: "openmsx",
            profile_id: profile.profile_id.clone(),
            profile_path: Some(profile.executable.path.clone()),
        };
        let plan = build_openmsx_command_plan(&identity("MSX"), &offered);
        assert_eq!(&plan.command.expect("command").executable, chosen);
    }
    choose("openMSX", None);
}
