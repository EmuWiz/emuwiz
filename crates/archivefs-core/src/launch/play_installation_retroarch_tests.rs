//! RetroArch's shared answer with two copies: each answer the shared answer
//! can give. Nothing is started; the environment reports are built by hand.

use std::path::{Path, PathBuf};

use super::*;
use crate::emulator_environment::retroarch::{
    AppImageCandidate, AppImageIdentificationConfidence, ConfigAssociation, ConfigFileFinding,
    ConfigReadOutcome, CoreFinding, CoreInfoFinding, DirectoryProbeFinding, Evidence,
    ExecutableState, RetroArchPlaylistInventory, RetroArchProfile, SaveDirectoryFinding,
    SaveDirectoryStatus,
};
use crate::emulator_environment::{EncodedPath, FsProbe};
use crate::launch::play_installation::installation_for_play;

fn path(text: &str) -> EncodedPath {
    EncodedPath::from_path(&PathBuf::from(text))
}

fn core(stem: &str) -> CoreFinding {
    core_in(stem, "/cores")
}

fn core_in(stem: &str, folder: &str) -> CoreFinding {
    CoreFinding {
        file_name: path(&format!("{stem}_libretro.so")),
        full_path: path(&format!("{folder}/{stem}_libretro.so")),
        core_stem: stem.into(),
        info: CoreInfoFinding::Found {
            display_name: None,
            display_version: None,
            system_name: Some("PlayStation".into()),
            supported_extensions: Vec::new(),
            core_name: Some(stem.into()),
            manufacturer: None,
            categories: None,
            database: None,
            firmware: Vec::new(),
        },
    }
}

fn profile(kind: ProfileKind, scope: ProfileScope, config: &str) -> RetroArchProfile {
    RetroArchProfile {
        profile_kind: kind,
        scope,
        evidence: Evidence {
            executables: Vec::new(),
            flatpak_metadata_found: false,
            flatpak_program: None,
            config_directory_found: true,
            config_file_found: true,
        },
        config_directory: DirectoryProbeFinding {
            path: path(config),
            probe: FsProbe::PresentDirectory,
        },
        config_file: ConfigFileFinding {
            path: path(&format!("{config}/retroarch.cfg")),
            probe: FsProbe::PresentFile,
            read: ConfigReadOutcome::NotAttempted,
        },
        paths: Vec::new(),
        cores: vec![core("swanstation")],
        playlists: RetroArchPlaylistInventory {
            directory: None,
            playlists: Vec::new(),
            diagnostics: Vec::new(),
            complete: true,
        },
        app_images: Vec::new(),
        save_directories: Vec::new(),
        diagnostics: Vec::new(),
    }
}

fn native(programs: &[&str]) -> RetroArchProfile {
    let mut found = profile(
        ProfileKind::Native,
        ProfileScope::User,
        "/home/p/.config/retroarch",
    );
    found.evidence.executables = programs.iter().map(|program| path(program)).collect();
    found
}

fn flatpak(installed: bool) -> RetroArchProfile {
    let mut found = profile(
        ProfileKind::Flatpak,
        ProfileScope::User,
        "/home/p/.var/app/org.libretro.RetroArch/config/retroarch",
    );
    found.evidence.flatpak_metadata_found = installed;
    found.evidence.flatpak_program = installed.then(|| path("/usr/bin/flatpak"));
    found.cores = vec![core_in(
        "swanstation",
        "/home/p/.var/app/org.libretro.RetroArch/config/retroarch/cores",
    )];
    found
}

fn appimage(file: &str) -> RetroArchProfile {
    let mut found = profile(
        ProfileKind::AppImage,
        ProfileScope::User,
        "/home/p/Apps/ra.config",
    );
    found.app_images = vec![AppImageCandidate {
        path: path(file),
        probe: FsProbe::PresentFile,
        executable: Some(ExecutableState::Executable),
        filename_evidence: true,
        desktop_evidence: Vec::new(),
        confidence: AppImageIdentificationConfidence::Exact,
        config_association: ConfigAssociation::SharesNativeProfile,
    }];
    found
}

fn report(profiles: Vec<RetroArchProfile>) -> RetroArchEnvironmentReport {
    RetroArchEnvironmentReport {
        format_version: 1,
        profiles,
        diagnostics: Vec::new(),
    }
}

fn reference(kind: ProfileKind) -> ProfileRef {
    ProfileRef {
        profile_kind: kind,
        scope: ProfileScope::User,
    }
}

fn asked(kind: ProfileKind, report: &RetroArchEnvironmentReport) -> PlayInstallation {
    answer(reference(kind), "swanstation", Ok(report), &|_| None)
}

fn exact(answer: PlayInstallation) -> PlayInstallationFacts {
    match answer {
        PlayInstallation::Exact(facts) => *facts,
        other => panic!("expected the exact copy, got {other:?}"),
    }
}

#[test]
fn a_native_copy_is_named_with_its_program_settings_folder_and_core() {
    let facts = exact(asked(
        ProfileKind::Native,
        &report(vec![native(&["/usr/bin/retroarch"])]),
    ));
    assert_eq!(facts.emulator, "retroarch");
    assert_eq!(facts.kind, InstallKind::Native);
    assert_eq!(facts.program, PathBuf::from("/usr/bin/retroarch"));
    assert_eq!(facts.launch, LaunchInstallation::Native);
    assert_eq!(
        facts.settings_folder,
        PathBuf::from("/home/p/.config/retroarch")
    );
    assert_eq!(facts.core.as_deref(), Some("swanstation"));
    assert_eq!(
        facts.core_library,
        Some(PathBuf::from("/cores/swanstation_libretro.so"))
    );
    assert_eq!(facts.save_folders_state, SaveFoldersState::Known);
    assert!(facts.save_folders.is_empty(), "not set is Known and empty");
    assert_eq!(
        facts.config_file,
        Some(PathBuf::from("/home/p/.config/retroarch/retroarch.cfg"))
    );
}

#[test]
fn with_two_copies_each_candidate_gets_its_own_copy_and_no_other() {
    let both = report(vec![native(&["/usr/bin/retroarch"]), flatpak(true)]);
    let native_copy = exact(asked(ProfileKind::Native, &both));
    let flatpak_copy = exact(asked(ProfileKind::Flatpak, &both));
    assert_eq!(native_copy.kind, InstallKind::Native);
    assert_eq!(native_copy.program, PathBuf::from("/usr/bin/retroarch"));
    assert_eq!(
        flatpak_copy.kind,
        InstallKind::Flatpak {
            app_id: "org.libretro.RetroArch".into(),
            scope: FlatpakScope::User
        }
    );
    assert_eq!(flatpak_copy.program, PathBuf::from("/usr/bin/flatpak"));
    assert_eq!(
        flatpak_copy.settings_folder,
        PathBuf::from("/home/p/.var/app/org.libretro.RetroArch/config/retroarch")
    );
    assert_ne!(native_copy.settings_folder, flatpak_copy.settings_folder);
    assert_ne!(native_copy.profile_id, flatpak_copy.profile_id);
}

#[test]
fn an_appimage_copy_reads_its_own_settings_file() {
    let both = report(vec![
        native(&["/usr/bin/retroarch"]),
        appimage("/home/p/Apps/RetroArch.AppImage"),
    ]);
    let facts = exact(asked(ProfileKind::AppImage, &both));
    assert_eq!(facts.kind, InstallKind::AppImage);
    assert_eq!(
        facts.program,
        PathBuf::from("/home/p/Apps/RetroArch.AppImage")
    );
    assert_eq!(
        facts.config_file,
        Some(PathBuf::from("/home/p/Apps/ra.config/retroarch.cfg"))
    );
}

#[test]
fn two_programs_for_one_copy_is_ambiguous_as_play_says() {
    let answer = asked(
        ProfileKind::Native,
        &report(vec![native(&["/usr/bin/retroarch", "/opt/ra/retroarch"])]),
    );
    match answer {
        PlayInstallation::Ambiguous { emulator, reason } => {
            assert_eq!(emulator, "retroarch");
            assert!(reason.contains("/usr/bin/retroarch") && reason.contains("/opt/ra/retroarch"));
        }
        other => panic!("expected Ambiguous, got {other:?}"),
    }
}

#[test]
fn a_copy_core_or_program_that_is_gone_is_gone() {
    let gone_with = |answer: PlayInstallation| match answer {
        PlayInstallation::Gone { what, .. } => what,
        other => panic!("expected Gone, got {other:?}"),
    };
    // The chosen copy is no longer found at all.
    assert!(
        gone_with(asked(
            ProfileKind::Flatpak,
            &report(vec![native(&["/usr/bin/retroarch"])])
        ))
        .contains("no longer there")
    );
    // The copy is there but its program is not.
    assert!(
        gone_with(asked(ProfileKind::Native, &report(vec![native(&[])])))
            .contains("no RetroArch program")
    );
    // A Flatpak folder outlives its uninstall; nothing can start from it.
    assert!(
        gone_with(asked(ProfileKind::Flatpak, &report(vec![flatpak(false)])))
            .contains("not installed")
    );
    // The core the candidate names is no longer in that copy.
    assert!(
        gone_with(answer(
            reference(ProfileKind::Native),
            "mednafen_psx",
            Ok(&report(vec![native(&["/usr/bin/retroarch"])])),
            &|_| None
        ))
        .contains("mednafen_psx")
    );
}

#[test]
fn a_refused_discovery_is_gone_with_its_own_sentence() {
    match answer(
        reference(ProfileKind::Native),
        "swanstation",
        Err("the chosen copy is gone"),
        &|_| None,
    ) {
        PlayInstallation::Gone { what, .. } => assert_eq!(what, "the chosen copy is gone"),
        other => panic!("expected Gone, got {other:?}"),
    }
}

#[test]
fn configured_save_folders_come_from_that_copys_settings() {
    let mut copy = native(&["/usr/bin/retroarch"]);
    let finding = |purpose, key, folder: &str| SaveDirectoryFinding {
        purpose,
        config_key: key,
        core_name: None,
        settings_file: path("/home/p/.config/retroarch/retroarch.cfg"),
        directory: Some(path(folder)),
        status: SaveDirectoryStatus::Usable,
    };
    copy.save_directories = vec![
        finding(PathPurpose::Saves, "savefile_directory", "/home/p/ra/saves"),
        finding(
            PathPurpose::SaveStates,
            "savestate_directory",
            "/home/p/ra/states",
        ),
    ];
    let facts = exact(asked(ProfileKind::Native, &report(vec![copy])));
    let folders: Vec<_> = facts
        .save_folders
        .iter()
        .map(|folder| (folder.kind, folder.path.clone()))
        .collect();
    assert_eq!(
        folders,
        vec![
            (
                SaveFolderKind::BatterySaves,
                PathBuf::from("/home/p/ra/saves")
            ),
            (
                SaveFolderKind::SaveStates,
                PathBuf::from("/home/p/ra/states")
            ),
        ]
    );
}

#[test]
fn the_saved_choice_is_named_as_gone_unreadable_or_not_the_problem() {
    let temp = tempfile::TempDir::new().unwrap();
    let program = temp.path().join("program.txt");
    let flatpak_file = temp.path().join("flatpak.txt");
    let (user, system) = (temp.path().join("u"), temp.path().join("s"));
    let at = || choice_sentence_at(&program, &flatpak_file, &user, &system);
    // Nothing saved: the choice is not why discovery refused.
    assert_eq!(at(), None);
    // A choice that names a program which is not there.
    std::fs::write(&program, "/nowhere/retroarch\n").unwrap();
    assert!(at().unwrap().contains("can't be found"));
    // A choice that cannot be read at all is said as unreadable, never as automatic.
    std::fs::write(&program, "relative/retroarch\n").unwrap();
    assert!(at().unwrap().contains("can't be read"));
}

fn candidate(
    blockers: Vec<crate::launch::readiness::LaunchBlocker>,
    warnings: Vec<crate::launch::readiness::LaunchWarning>,
) -> crate::launch::planning::LaunchCandidate {
    use crate::launch::planning::{
        CandidatePreference, LaunchCandidate, LaunchContentRef, LaunchTarget,
    };
    use crate::launch::readiness::{FirmwareReadiness, LaunchReadiness};
    LaunchCandidate {
        target: LaunchTarget::RetroArchCore {
            profile: reference(ProfileKind::Native),
            core_stem: "swanstation".into(),
            platform_id: "PSX",
        },
        content: LaunchContentRef {
            kind: None,
            container: None,
            resolved_path: Some(PathBuf::from("/games/a.chd")),
            requires_mount: false,
            provenance: String::new(),
        },
        firmware: FirmwareReadiness::NotRequired,
        readiness: if blockers.is_empty() {
            LaunchReadiness::Ready
        } else {
            LaunchReadiness::Blocked
        },
        blockers,
        warnings,
        preference: CandidatePreference::Undetermined,
    }
}

#[test]
fn a_tied_candidate_is_ambiguous_and_a_refused_one_is_gone() {
    use crate::launch::readiness::{
        LaunchBlocker, LaunchBlockerKind, LaunchWarning, LaunchWarningKind,
    };
    let tie_by_core = candidate(
        vec![LaunchBlocker::new(
            LaunchBlockerKind::AmbiguousCore,
            "two cores",
        )],
        Vec::new(),
    );
    let tie_by_copy = candidate(
        Vec::new(),
        vec![LaunchWarning::new(
            LaunchWarningKind::MultipleEligibleProfiles,
            "two copies",
        )],
    );
    for tied in [tie_by_core, tie_by_copy] {
        match installation_for_play(&tied) {
            PlayInstallation::Ambiguous { emulator, reason } => {
                assert_eq!(emulator, "retroarch");
                assert!(reason.contains("Emulator Setup"));
            }
            other => panic!("a tied candidate must be Ambiguous, got {other:?}"),
        }
    }
    let refused = candidate(
        vec![LaunchBlocker::new(
            LaunchBlockerKind::CoreMissing,
            "the core is not installed",
        )],
        Vec::new(),
    );
    match installation_for_play(&refused) {
        PlayInstallation::Gone { what, .. } => assert_eq!(what, "the core is not installed"),
        other => panic!("a candidate Play refuses must be Gone, got {other:?}"),
    }
}

#[test]
fn an_appimage_without_a_settings_file_a_lossy_settings_path_and_a_core_outside_a_flatpak_are_gone()
{
    let gone_with = |answer: PlayInstallation| match answer {
        PlayInstallation::Gone { what, .. } => what,
        other => panic!("expected Gone, got {other:?}"),
    };
    let mut image = appimage("/home/p/Apps/RetroArch.AppImage");
    image.config_file.probe = FsProbe::Missing;
    assert!(
        gone_with(asked(ProfileKind::AppImage, &report(vec![image])))
            .contains("settings file is unavailable")
    );
    let mut lossy = native(&["/usr/bin/retroarch"]);
    lossy.config_file.path.lossy = true;
    assert!(gone_with(asked(ProfileKind::Native, &report(vec![lossy]))).contains("settings file"));
    let mut outside = flatpak(true);
    outside.cores = vec![core_in("swanstation", "/opt/cores")];
    assert!(
        gone_with(asked(ProfileKind::Flatpak, &report(vec![outside])))
            .contains("outside the Flatpak")
    );
}

#[test]
fn save_folders_that_cannot_be_told_are_left_out_and_say_so() {
    let mut copy = native(&["/usr/bin/retroarch"]);
    copy.save_directories = vec![SaveDirectoryFinding {
        purpose: PathPurpose::Saves,
        config_key: "savefile_directory",
        core_name: None,
        settings_file: path("/home/p/.config/retroarch/retroarch.cfg"),
        directory: Some(path("/home/p/ra/saves")),
        status: SaveDirectoryStatus::Usable,
    }];
    let rep = report(vec![copy]);
    let told = |uncertainty: Option<String>| {
        exact(answer(
            reference(ProfileKind::Native),
            "swanstation",
            Ok(&rep),
            &move |_| uncertainty.clone(),
        ))
    };
    let known = told(None);
    assert_eq!(known.save_folders_state, SaveFoldersState::Known);
    assert_eq!(known.save_folders.len(), 1);
    let unsure = told(Some("sorting is on".into()));
    assert_eq!(
        unsure.save_folders_state,
        SaveFoldersState::CannotTell("sorting is on".into())
    );
    assert!(unsure.save_folders.is_empty());
}

#[test]
fn settings_that_move_saves_are_noticed_in_the_real_settings_files() {
    let write = |cfg: &str, extra: &dyn Fn(&Path)| {
        let temp = tempfile::TempDir::new().unwrap();
        std::fs::write(temp.path().join("retroarch.cfg"), cfg).unwrap();
        extra(temp.path());
        let mut copy = native(&["/usr/bin/retroarch"]);
        copy.config_directory.path = path(temp.path().to_str().unwrap());
        copy.config_file.path = path(temp.path().join("retroarch.cfg").to_str().unwrap());
        save_folders_uncertainty(&copy)
    };
    let nothing = |_: &Path| {};
    assert_eq!(
        write(
            "savefile_directory = \"/s\"\nsavestate_directory = \"/t\"\n",
            &nothing
        ),
        None
    );
    assert_eq!(
        write(
            "savefiles_in_content_dir = \"false\"\nsort_savefiles_enable = \"false\"\n",
            &nothing
        ),
        None
    );
    for on in [
        "savefiles_in_content_dir = \"true\"",
        "savestates_in_content_dir = \"true\"",
        "sort_savefiles_enable = \"true\"",
        "sort_savestates_by_content_enable = \"true\"",
        "#include \"/other.cfg\"",
        "savefile_directory = \"/a\"\nsavefile_directory = \"/b\"",
    ] {
        assert!(write(on, &nothing).is_some(), "{on} must be noticed");
    }
    // A core's own override is read elsewhere; a per-game one is not.
    let core_only = |dir: &Path| {
        std::fs::create_dir_all(dir.join("config/SwanStation")).unwrap();
        std::fs::write(dir.join("config/SwanStation/SwanStation.cfg"), "").unwrap();
    };
    assert_eq!(write("", &core_only), None);
    let per_game = |dir: &Path| {
        std::fs::create_dir_all(dir.join("config/SwanStation")).unwrap();
        std::fs::write(dir.join("config/SwanStation/Final Fantasy VII.cfg"), "").unwrap();
    };
    assert!(write("", &per_game).is_some());
    // Settings that cannot be read at all are never "nothing set".
    let mut missing = native(&["/usr/bin/retroarch"]);
    missing.config_file.path = path("/nonexistent/retroarch.cfg");
    assert!(save_folders_uncertainty(&missing).is_some());
}

#[test]
fn a_cores_own_settings_are_read_for_what_moves_saves() {
    let with_core_file = |text: &str| {
        let temp = tempfile::TempDir::new().unwrap();
        std::fs::write(temp.path().join("retroarch.cfg"), "").unwrap();
        std::fs::create_dir_all(temp.path().join("config/SwanStation")).unwrap();
        std::fs::write(temp.path().join("config/SwanStation/SwanStation.cfg"), text).unwrap();
        let mut copy = native(&["/usr/bin/retroarch"]);
        copy.config_directory.path = path(temp.path().to_str().unwrap());
        copy.config_file.path = path(temp.path().join("retroarch.cfg").to_str().unwrap());
        save_folders_uncertainty(&copy)
    };
    assert_eq!(
        with_core_file("savefile_directory = \"/own/saves\"\n"),
        None
    );
    assert_eq!(with_core_file("sort_savefiles_enable = \"false\"\n"), None);
    for on in [
        "savefiles_in_content_dir = \"true\"",
        "savestates_in_content_dir = \"true\"",
        "sort_savefiles_enable = \"true\"",
        "sort_savestates_enable = \"true\"",
        "sort_savefiles_by_content_enable = \"true\"",
        "sort_savestates_by_content_enable = \"true\"",
        "#include \"/other.cfg\"",
    ] {
        let reason =
            with_core_file(on).unwrap_or_else(|| panic!("{on} in a core file must be noticed"));
        assert!(reason.contains("core settings"), "{reason}");
    }
}
