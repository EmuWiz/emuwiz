use std::path::PathBuf;

use super::*;
use crate::launch::planning::{
    CandidatePreference, LaunchContainerKind, LaunchContentKind, LaunchContentRef, ResolvedIdentity,
};
use crate::launch::readiness::{FirmwareReadiness, LaunchReadiness};
use crate::patch_manager::DolphinLaunchBlockerKind;

fn resolved() -> CanonicalIdentityStatus {
    resolved_platform("GameCube", "GALE01")
}

fn resolved_platform(platform_id: &str, game_key: &str) -> CanonicalIdentityStatus {
    CanonicalIdentityStatus::Resolved(ResolvedIdentity {
        platform_id: platform_id.to_string(),
        game_key: game_key.to_string(),
    })
}

fn candidate(path: Option<PathBuf>) -> LaunchCandidate {
    LaunchCandidate {
        target: LaunchTarget::Standalone {
            adapter_id: "dolphin",
            profile_id: "dolphin-native".to_string(),
            profile_path: None,
        },
        content: LaunchContentRef {
            kind: Some(LaunchContentKind::OpticalDisc),
            container: Some(LaunchContainerKind::PlainFile),
            resolved_path: path,
            requires_mount: false,
            provenance: "already resolved content".to_string(),
        },
        firmware: FirmwareReadiness::NotRequired,
        blockers: Vec::new(),
        warnings: Vec::new(),
        readiness: LaunchReadiness::Ready,
        preference: CandidatePreference::SoleEligible,
    }
}

fn default_native_binding(
    executable: &str,
) -> Result<DolphinNativeLaunchBinding, DolphinLaunchBlocker> {
    Ok(DolphinNativeLaunchBinding {
        executable: PathBuf::from(executable),
        installation: crate::launch::installation::LaunchInstallation::Native,
        user_directory_mode: DolphinUserDirectoryMode::DefaultNative,
    })
}

fn explicit_root_binding(
    executable: &str,
    root: &str,
) -> Result<DolphinNativeLaunchBinding, DolphinLaunchBlocker> {
    Ok(DolphinNativeLaunchBinding {
        executable: PathBuf::from(executable),
        installation: crate::launch::installation::LaunchInstallation::Native,
        user_directory_mode: DolphinUserDirectoryMode::ExplicitRoot(PathBuf::from(root)),
    })
}

fn has_blocker(plan: &DolphinCommandPlan, kind: LaunchBlockerKind) -> bool {
    plan.blockers.iter().any(|blocker| blocker.kind == kind)
}

#[test]
fn default_native_produces_exact_argv() {
    let plan = build_dolphin_command_plan(
        &resolved(),
        &candidate(Some(PathBuf::from("/games/Wind Waker.iso"))),
        &default_native_binding("/usr/bin/dolphin-emu"),
    );
    let command = plan.command.expect("a valid native binding plans");
    assert!(plan.blockers.is_empty());
    assert_eq!(command.executable, PathBuf::from("/usr/bin/dolphin-emu"));
    assert_eq!(
        command.arguments,
        vec![
            OsString::from("-e"),
            OsString::from("/games/Wind Waker.iso"),
        ]
    );
    assert_eq!(command.working_directory, None);
    assert_eq!(
        command.selection.user_directory_mode,
        DolphinUserDirectoryMode::DefaultNative
    );
    assert_eq!(command.selection.platform_id, "GameCube");
    assert_eq!(command.selection.game_id, "GALE01");
    assert_eq!(
        command.command_spec(),
        crate::launch::process_spawn::LaunchCommandSpec {
            executable: PathBuf::from("/usr/bin/dolphin-emu"),
            arguments: vec![
                OsString::from("-e"),
                OsString::from("/games/Wind Waker.iso")
            ],
            working_directory: None,
        }
    );
}

#[test]
fn appimage_and_flatpak_wrap_dolphin_arguments_without_rewriting_them() {
    let path = PathBuf::from("/games/GC Collection/Wind Waker.iso");
    let appimage = build_dolphin_command_plan(
        &resolved(),
        &candidate(Some(path.clone())),
        &Ok(DolphinNativeLaunchBinding {
            executable: "/apps/Dolphin.AppImage".into(),
            installation: crate::launch::installation::LaunchInstallation::AppImage {
                extract_and_run: false,
            },
            user_directory_mode: DolphinUserDirectoryMode::DefaultNative,
        }),
    )
    .command
    .unwrap();
    assert_eq!(appimage.executable, PathBuf::from("/apps/Dolphin.AppImage"));
    assert_eq!(
        appimage.arguments,
        vec!["-e".into(), path.clone().into_os_string()]
    );

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("GC Collection ; $(inert).iso");
    std::fs::write(&path, b"disc").unwrap();
    let flatpak = build_dolphin_command_plan(
        &resolved(),
        &candidate(Some(path.clone())),
        &flatpak_binding(),
    )
    .command
    .unwrap();
    let mut grant = OsString::from("--filesystem=");
    grant.push(&path);
    grant.push(":ro");
    assert_eq!(
        flatpak.arguments,
        vec![
            "run".into(),
            grant,
            "org.DolphinEmu.dolphin-emu".into(),
            "-e".into(),
            path.into_os_string(),
        ]
    );
}

#[test]
fn explicit_root_produces_exact_argv() {
    let plan = build_dolphin_command_plan(
        &resolved(),
        &candidate(Some(PathBuf::from("/games/game.gcm"))),
        &explicit_root_binding("/opt/dolphin/dolphin-emu", "/profiles/dolphin-portable"),
    );
    let command = plan.command.expect("a valid explicit-root binding plans");
    assert!(plan.blockers.is_empty());
    assert_eq!(
        command.arguments,
        vec![
            OsString::from("-u"),
            OsString::from("/profiles/dolphin-portable"),
            OsString::from("-e"),
            OsString::from("/games/game.gcm"),
        ]
    );
}

#[test]
fn gcm_extension_is_accepted() {
    let plan = build_dolphin_command_plan(
        &resolved(),
        &candidate(Some(PathBuf::from("/games/game.gcm"))),
        &default_native_binding("/usr/bin/dolphin-emu"),
    );
    assert!(plan.command.is_some());
}

#[test]
fn unsupported_extension_is_rejected() {
    let plan = build_dolphin_command_plan(
        &resolved(),
        &candidate(Some(PathBuf::from("/games/game.zip"))),
        &default_native_binding("/usr/bin/dolphin-emu"),
    );
    assert!(plan.command.is_none());
    assert!(has_blocker(
        &plan,
        LaunchBlockerKind::DolphinContentFormatUnsupported
    ));
}

#[test]
fn wrong_platform_is_rejected() {
    let identity = resolved_platform("PlayStation 2", "SLUS-12345");
    let plan = build_dolphin_command_plan(
        &identity,
        &candidate(Some(PathBuf::from("/games/game.iso"))),
        &default_native_binding("/usr/bin/dolphin-emu"),
    );
    assert!(plan.command.is_none());
    assert!(has_blocker(
        &plan,
        LaunchBlockerKind::DolphinPlatformMismatch
    ));
}

#[test]
fn rvz_and_ciso_accept_verified_gamecube_or_wii_identities() {
    for (platform, game_id) in [("GameCube", "GALE01"), ("Wii", "RMCE01")] {
        for extension in ["rvz", "ciso"] {
            let plan = build_dolphin_command_plan(
                &resolved_platform(platform, game_id),
                &candidate(Some(PathBuf::from(format!("/games/game.{extension}")))),
                &default_native_binding("/usr/bin/dolphin-emu"),
            );
            assert!(
                plan.command.is_some(),
                "{platform} .{extension} should be ready"
            );
        }
    }
}

#[test]
fn wbfs_requires_a_verified_wii_identity() {
    let wii = build_dolphin_command_plan(
        &resolved_platform("Wii", "RMCE01"),
        &candidate(Some(PathBuf::from("/games/game.wbfs"))),
        &default_native_binding("/usr/bin/dolphin-emu"),
    );
    assert!(wii.command.is_some());

    let gamecube = build_dolphin_command_plan(
        &resolved(),
        &candidate(Some(PathBuf::from("/games/game.wbfs"))),
        &default_native_binding("/usr/bin/dolphin-emu"),
    );
    assert!(gamecube.command.is_none());
    assert!(has_blocker(
        &gamecube,
        LaunchBlockerKind::DolphinContentFormatUnsupported
    ));
}

#[test]
fn empty_game_id_is_not_launchable_even_with_a_supported_extension() {
    let plan = build_dolphin_command_plan(
        &resolved_platform("GameCube", ""),
        &candidate(Some(PathBuf::from("/games/game.rvz"))),
        &default_native_binding("/usr/bin/dolphin-emu"),
    );
    assert!(plan.command.is_none());
    assert!(has_blocker(&plan, LaunchBlockerKind::DolphinGameIdMissing));
}

#[test]
fn unresolved_and_conflicting_identity_are_rejected() {
    let unresolved = build_dolphin_command_plan(
        &CanonicalIdentityStatus::Unknown,
        &candidate(Some(PathBuf::from("/games/game.iso"))),
        &default_native_binding("/usr/bin/dolphin-emu"),
    );
    assert!(has_blocker(
        &unresolved,
        LaunchBlockerKind::IdentityUnresolved
    ));

    let conflicting = build_dolphin_command_plan(
        &CanonicalIdentityStatus::Conflicting,
        &candidate(Some(PathBuf::from("/games/game.iso"))),
        &default_native_binding("/usr/bin/dolphin-emu"),
    );
    assert!(has_blocker(
        &conflicting,
        LaunchBlockerKind::IdentityConflict
    ));
}

#[test]
fn unsafe_or_unsupported_binding_is_rejected() {
    let ambiguous = Err(crate::patch_manager::DolphinLaunchBlocker {
        kind: DolphinLaunchBlockerKind::AmbiguousExecutable,
        detail: "2 viable executables match this profile".to_string(),
    });
    let plan = build_dolphin_command_plan(
        &resolved(),
        &candidate(Some(PathBuf::from("/games/game.iso"))),
        &ambiguous,
    );
    assert!(plan.command.is_none());
    assert!(has_blocker(
        &plan,
        LaunchBlockerKind::DolphinBindingUnavailable
    ));

    let unsupported = Err(crate::patch_manager::DolphinLaunchBlocker {
        kind: DolphinLaunchBlockerKind::UnsupportedInstallationType,
        detail: "Flatpak Dolphin installations are not supported".to_string(),
    });
    let plan = build_dolphin_command_plan(
        &resolved(),
        &candidate(Some(PathBuf::from("/games/game.iso"))),
        &unsupported,
    );
    assert!(plan.command.is_none());
    assert!(has_blocker(
        &plan,
        LaunchBlockerKind::DolphinBindingUnavailable
    ));
}

#[test]
fn mounted_or_archive_content_is_rejected() {
    let mut requires_mount = candidate(None);
    requires_mount.content.requires_mount = true;
    let plan = build_dolphin_command_plan(
        &resolved(),
        &requires_mount,
        &default_native_binding("/usr/bin/dolphin-emu"),
    );
    assert!(plan.command.is_none());
    assert!(has_blocker(&plan, LaunchBlockerKind::ContentNotResolved));

    let archive = candidate(Some(PathBuf::from("/games/archive.zip")));
    let plan = build_dolphin_command_plan(
        &resolved(),
        &archive,
        &default_native_binding("/usr/bin/dolphin-emu"),
    );
    assert!(plan.command.is_none());
    assert!(has_blocker(
        &plan,
        LaunchBlockerKind::DolphinContentFormatUnsupported
    ));
}

#[test]
fn shell_looking_and_unicode_paths_remain_individual_arguments() {
    let game = PathBuf::from("/games/odd $name; \"quoted\" 日本語.iso");
    let root = "/profiles/odd root; $value \"日本語\"";
    let plan = build_dolphin_command_plan(
        &resolved(),
        &candidate(Some(game.clone())),
        &explicit_root_binding("/opt/Dolphin Emu/dolphin-emu; $safe", root),
    );
    let command = plan
        .command
        .expect("special characters are path data, not shell syntax");
    assert_eq!(
        command.executable,
        PathBuf::from("/opt/Dolphin Emu/dolphin-emu; $safe")
    );
    assert_eq!(command.arguments.len(), 4);
    assert_eq!(command.arguments[0], OsString::from("-u"));
    assert_eq!(command.arguments[1], OsString::from(root));
    assert_eq!(command.arguments[2], OsString::from("-e"));
    assert_eq!(command.arguments[3], game.into_os_string());
}

#[test]
fn non_dolphin_candidate_is_rejected() {
    let mut other = candidate(Some(PathBuf::from("/games/game.iso")));
    other.target = LaunchTarget::Standalone {
        adapter_id: "duckstation",
        profile_id: "native".to_string(),
        profile_path: None,
    };
    let plan = build_dolphin_command_plan(
        &resolved(),
        &other,
        &default_native_binding("/usr/bin/dolphin-emu"),
    );
    assert!(plan.command.is_none());
    assert!(has_blocker(
        &plan,
        LaunchBlockerKind::DolphinCandidateRequired
    ));
}

#[test]
fn blocked_candidate_is_not_reauthorized() {
    let mut blocked = candidate(Some(PathBuf::from("/games/game.iso")));
    blocked.readiness = LaunchReadiness::Blocked;
    blocked.blockers.push(LaunchBlocker::new(
        LaunchBlockerKind::ProfileIneligible,
        "the discovered profile is not eligible",
    ));
    let plan = build_dolphin_command_plan(
        &resolved(),
        &blocked,
        &default_native_binding("/usr/bin/dolphin-emu"),
    );
    assert!(plan.command.is_none());
    assert!(has_blocker(&plan, LaunchBlockerKind::ProfileIneligible));
}

fn flatpak_binding() -> Result<DolphinNativeLaunchBinding, DolphinLaunchBlocker> {
    Ok(DolphinNativeLaunchBinding {
        executable: "/usr/bin/flatpak".into(),
        installation: crate::launch::installation::LaunchInstallation::flatpak(
            "org.DolphinEmu.dolphin-emu",
        )
        .unwrap(),
        user_directory_mode: DolphinUserDirectoryMode::DefaultNative,
    })
}

#[test]
fn flatpak_refuses_missing_content_and_reserved_runtime_paths() {
    for path in [
        "/games/missing.iso",
        "/usr/share/game.iso",
        "/run/host/game.iso",
    ] {
        let plan = build_dolphin_command_plan(
            &resolved(),
            &candidate(Some(path.into())),
            &flatpak_binding(),
        );
        assert!(plan.command.is_none(), "must refuse {path}");
    }
}

#[test]
fn flatpak_refuses_foreign_app_or_explicit_user_root() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("game.iso");
    std::fs::write(&path, b"disc").unwrap();
    for foreign_app in [false, true] {
        let mut binding = flatpak_binding().unwrap();
        if foreign_app {
            binding.installation =
                crate::launch::installation::LaunchInstallation::flatpak("org.other.Emulator")
                    .unwrap();
        } else {
            binding.user_directory_mode =
                DolphinUserDirectoryMode::ExplicitRoot(directory.path().into());
        }
        let plan =
            build_dolphin_command_plan(&resolved(), &candidate(Some(path.clone())), &Ok(binding));
        assert!(plan.command.is_none());
    }
}

#[test]
#[cfg(unix)]
fn flatpak_checks_read_only_files_companions_and_symlink_ancestors() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("disc.WBFS");
    std::fs::write(&path, b"disc").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444)).unwrap();
    let companion = path.with_extension("WBF1");
    let first = flatpak::inspect(&path).unwrap();
    assert_eq!(first.visibility.grants().len(), 1);
    assert!(
        first
            .visibility
            .flatpak_options()
            .unwrap()
            .iter()
            .all(|arg| arg.to_str().unwrap().ends_with(":ro"))
    );
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    std::fs::write(&path, b"changed").unwrap();
    assert_ne!(flatpak::inspect(&path).unwrap(), first);
    std::fs::write(&companion, b"continuation").unwrap();
    assert!(flatpak::inspect(&path).is_err());
    std::fs::remove_file(&companion).unwrap();
    symlink(&path, &companion).unwrap();
    assert!(flatpak::inspect(&path).is_err());
    std::fs::remove_file(&companion).unwrap();
    std::fs::write(path.with_extension("WBF2"), b"gap").unwrap();
    assert!(flatpak::inspect(&path).is_err());
    std::fs::remove_file(path.with_extension("WBF2")).unwrap();
    let alias = directory.path().join("alias");
    symlink(directory.path(), &alias).unwrap();
    assert!(flatpak::inspect(&alias.join("disc.WBFS")).is_err());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
    assert!(flatpak::inspect(&path).is_err());
}

/// Dolphin keeps saves, states and settings by the game's ID in its own user
/// folder, never by where the file is: the same game from a loose file and from
/// a temporary copy in another folder is started with the same program and the
/// same user folder, and the path is the only thing that differs.
#[test]
fn the_same_game_from_two_places_differs_only_in_the_path_it_is_given() {
    let loose = PathBuf::from("/games/GameCube/Made Up.iso");
    let copy = PathBuf::from("/tmp/emuwiz-disc-play-1-abc/Made Up.iso");
    for binding in [
        default_native_binding("/usr/bin/dolphin-emu"),
        explicit_root_binding("/opt/dolphin/dolphin-emu", "/opt/dolphin/User"),
    ] {
        let plan_of = |path: &PathBuf| {
            build_dolphin_command_plan(&resolved(), &candidate(Some(path.clone())), &binding)
                .command
                .expect("a direct disc image launches")
        };
        let (from_loose, from_copy) = (plan_of(&loose), plan_of(&copy));
        assert_eq!(from_loose.executable, from_copy.executable);
        assert_eq!(from_loose.working_directory, from_copy.working_directory);
        assert_eq!(from_loose.selection.game_id, from_copy.selection.game_id);
        // Every argument but the path itself is the same, in the same place.
        let strip = |arguments: &[OsString], path: &PathBuf| -> Vec<OsString> {
            arguments
                .iter()
                .filter(|argument| argument.as_os_str() != path.as_os_str())
                .cloned()
                .collect()
        };
        assert_eq!(
            strip(&from_loose.arguments, &loose),
            strip(&from_copy.arguments, &copy)
        );
        assert_eq!(from_loose.arguments.len(), from_copy.arguments.len());
        assert!(
            from_loose
                .arguments
                .iter()
                .any(|a| a.as_os_str() == loose.as_os_str())
        );
        assert!(
            from_copy
                .arguments
                .iter()
                .any(|a| a.as_os_str() == copy.as_os_str())
        );
    }
}
