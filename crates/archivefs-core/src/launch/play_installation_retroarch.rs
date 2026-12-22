//! RetroArch's answer to "which installation does Play start?".
//!
//! Play has already chosen the copy and the core: the candidate names a
//! [`ProfileRef`] (native, AppImage or one Flatpak scope) and a core. This
//! reads the same discovery Play's command planning reads
//! ([`crate::launch::retroarch_command`]), including the saved installation
//! choice, and reports that copy. It adds no rule of its own: where Play's
//! planner finds more than one program for the copy it is `Ambiguous`, and
//! where Play could not start anything it is `Gone`.

use std::path::{Path, PathBuf};

use super::{
    FlatpakScope, InstallKind, PlayInstallation, PlayInstallationFacts, SaveFolder, SaveFolderKind,
    gone,
};
use crate::emulator_environment::HostReadOnlyFilesystem;
use crate::emulator_environment::retroarch::installation_selection::{
    EXECUTABLE_OVERRIDE_FILE, FLATPAK_SELECTION_FILE, load_installation_selection_at,
};
use crate::emulator_environment::retroarch::{
    DiscoveryEnvironment, FLATPAK_APP_ID, PathPurpose, ProfileKind, ProfileRef, ProfileScope,
    RetroArchEnvironmentReport, discover_retroarch_environment,
};
use crate::launch::installation::LaunchInstallation;
use crate::launch::retroarch_command::{configured_save_directory, executable_paths};

const EMULATOR: &str = "retroarch";

/// The copy and core Play's candidate starts. Blocking filesystem work.
pub(super) fn for_play(profile: ProfileRef, core_stem: &str) -> PlayInstallation {
    let environment = DiscoveryEnvironment::from_process_environment();
    let report = discover_retroarch_environment(&HostReadOnlyFilesystem, &environment)
        .map_err(|error| choice_sentence(&environment).unwrap_or_else(|| error.to_string()));
    answer(profile, core_stem, report.as_ref().map_err(String::as_str))
}

/// Why the saved installation choice stops Play, in plain words: unreadable
/// is said as unreadable, a choice that is gone as gone. `None` when the
/// choice is not the problem.
fn choice_sentence(environment: &DiscoveryEnvironment) -> Option<String> {
    let program = crate::app_dirs::config_path(EXECUTABLE_OVERRIDE_FILE).ok()?;
    let flatpak = crate::app_dirs::config_path(FLATPAK_SELECTION_FILE).ok()?;
    choice_sentence_at(
        &program,
        &flatpak,
        &environment.user_flatpak_root,
        &environment.system_flatpak_root,
    )
}

pub(super) fn choice_sentence_at(
    program_file: &Path,
    flatpak_file: &Path,
    user_flatpak_root: &Path,
    system_flatpak_root: &Path,
) -> Option<String> {
    match load_installation_selection_at(
        program_file,
        flatpak_file,
        user_flatpak_root,
        system_flatpak_root,
    ) {
        Err(error) => Some(format!(
            "your saved RetroArch choice can't be read ({error}), so nothing is started in its place"
        )),
        Ok(Some(chosen)) => Some(format!(
            "the RetroArch you chose ({}) can't be found or isn't usable",
            chosen.display()
        )),
        Ok(None) => None,
    }
}

/// The answer for one candidate against an already discovered environment.
/// `report` is `Err(sentence)` when discovery itself refused.
pub(super) fn answer(
    profile_ref: ProfileRef,
    core_stem: &str,
    report: Result<&RetroArchEnvironmentReport, &str>,
) -> PlayInstallation {
    let report = match report {
        Ok(report) => report,
        Err(why) => return gone(EMULATOR, why),
    };
    let Some(profile) = report.profiles.iter().find(|profile| {
        profile.profile_kind == profile_ref.profile_kind && profile.scope == profile_ref.scope
    }) else {
        return gone(EMULATOR, "that RetroArch is no longer there");
    };
    let Some(core) = profile
        .cores
        .iter()
        .find(|core| core.core_stem == core_stem)
    else {
        return gone(
            EMULATOR,
            format!("the core {core_stem} is no longer installed in that RetroArch"),
        );
    };
    let scope = match profile.scope {
        ProfileScope::User => FlatpakScope::User,
        ProfileScope::System => FlatpakScope::System,
    };
    let exact = |encoded: &crate::emulator_environment::EncodedPath, what: &str| {
        if encoded.lossy {
            Err(format!("the {what} path can't be written exactly"))
        } else {
            Ok(PathBuf::from(&encoded.display))
        }
    };
    let (kind, program, launch) = match profile.profile_kind {
        ProfileKind::Flatpak => {
            if !profile.evidence.flatpak_metadata_found {
                return gone(EMULATOR, "the Flatpak RetroArch is not installed");
            }
            let Some(program) = &profile.evidence.flatpak_program else {
                return gone(EMULATOR, "no flatpak program was found to start RetroArch");
            };
            let program = match exact(program, "flatpak program") {
                Ok(program) => program,
                Err(why) => return gone(EMULATOR, why),
            };
            (
                InstallKind::Flatpak {
                    app_id: FLATPAK_APP_ID.into(),
                    scope,
                },
                program,
                LaunchInstallation::Flatpak {
                    app_id: FLATPAK_APP_ID.into(),
                },
            )
        }
        other => {
            let programs = executable_paths(profile);
            let [program] = programs.as_slice() else {
                return if programs.is_empty() {
                    gone(EMULATOR, "no RetroArch program was found for that copy")
                } else {
                    PlayInstallation::Ambiguous {
                        emulator: EMULATOR.into(),
                        reason: format!(
                            "more than one RetroArch program serves that copy: {}",
                            programs
                                .iter()
                                .map(|path| path.display.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                    }
                };
            };
            let program = match exact(program, "RetroArch program") {
                Ok(program) => program,
                Err(why) => return gone(EMULATOR, why),
            };
            if other == ProfileKind::AppImage {
                (
                    InstallKind::AppImage,
                    program,
                    LaunchInstallation::AppImage {
                        extract_and_run: false,
                    },
                )
            } else {
                (InstallKind::Native, program, LaunchInstallation::Native)
            }
        }
    };
    let settings_folder = match exact(&profile.config_directory.path, "settings folder") {
        Ok(folder) => folder,
        Err(why) => return gone(EMULATOR, why),
    };
    // An AppImage is started with `--config <file>`: that file is what it reads.
    let config_file = (profile.profile_kind == ProfileKind::AppImage)
        .then(|| exact(&profile.config_file.path, "settings file").ok())
        .flatten();
    let mut save_folders = Vec::new();
    for (purpose, folder_kind) in [
        (PathPurpose::Saves, SaveFolderKind::BatterySaves),
        (PathPurpose::SaveStates, SaveFolderKind::SaveStates),
    ] {
        if let Ok(Some(path)) = configured_save_directory(profile, core, purpose) {
            save_folders.push(SaveFolder {
                kind: folder_kind,
                path,
            });
        }
    }
    let core_library = match exact(&core.full_path, "core library") {
        Ok(path) => path,
        Err(why) => return gone(EMULATOR, why),
    };
    let name = match &kind {
        InstallKind::Flatpak {
            scope: FlatpakScope::System,
            ..
        } => "RetroArch, Flatpak (system)",
        InstallKind::Flatpak { .. } => "RetroArch, Flatpak",
        InstallKind::AppImage => "RetroArch, AppImage",
        _ => "RetroArch",
    };
    PlayInstallation::Exact(Box::new(PlayInstallationFacts {
        emulator: EMULATOR.into(),
        // "native/user" style: not the `native-user-<hash>` id of the cheat setup
        // profiles (`discover_retroarch_cheat_setup_profiles`); the two are not
        // interchangeable, and nothing compares them.
        profile_id: format!(
            "{}/{}",
            match profile.profile_kind {
                ProfileKind::Native => "native",
                ProfileKind::AppImage => "appimage",
                ProfileKind::Flatpak => "flatpak",
            },
            match profile.scope {
                ProfileScope::User => "user",
                ProfileScope::System => "system",
            }
        ),
        display_name: name.into(),
        kind,
        program,
        launch,
        settings_folder,
        config_file,
        overrides: Vec::new(),
        save_folders,
        core: Some(core_stem.to_string()),
        core_library: Some(core_library),
        shared_with: Vec::new(),
    }))
}

#[cfg(test)]
#[path = "play_installation_retroarch_tests.rs"]
mod tests;
