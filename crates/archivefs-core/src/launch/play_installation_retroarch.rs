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
    SaveFoldersState, gone,
};
use crate::emulator_environment::HostReadOnlyFilesystem;
use crate::emulator_environment::retroarch::installation_selection::{
    EXECUTABLE_OVERRIDE_FILE, FLATPAK_SELECTION_FILE, load_installation_selection_at,
};
use crate::emulator_environment::retroarch::{
    DiscoveryEnvironment, FLATPAK_APP_ID, PathPurpose, ProfileKind, ProfileRef, ProfileScope,
    RetroArchEnvironmentReport, RetroArchProfile, discover_retroarch_environment,
};
use crate::launch::installation::LaunchInstallation;
use crate::launch::retroarch_command::{
    configured_save_directory, executable_paths, flatpak_data_root,
};

const EMULATOR: &str = "retroarch";

/// The copy and core Play's candidate starts. Blocking filesystem work.
pub(super) fn for_play(profile: ProfileRef, core_stem: &str) -> PlayInstallation {
    let environment = DiscoveryEnvironment::from_process_environment();
    let report = discover_retroarch_environment(&HostReadOnlyFilesystem, &environment)
        .map_err(|error| choice_sentence(&environment).unwrap_or_else(|| error.to_string()));
    answer(
        profile,
        core_stem,
        report.as_ref().map_err(String::as_str),
        &save_folders_uncertainty,
    )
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
    save_uncertainty: &dyn Fn(&RetroArchProfile) -> Option<String>,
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
    // The settings file RetroArch reads. Play blocks an AppImage whose file is
    // missing (it is started with `--config <file>`) and any copy whose path
    // cannot be written exactly.
    let config_file = match exact(&profile.config_file.path, "settings file") {
        Ok(file) => file,
        Err(why) => return gone(EMULATOR, why),
    };
    if profile.profile_kind == ProfileKind::AppImage
        && profile.config_file.probe != crate::emulator_environment::FsProbe::PresentFile
    {
        return gone(
            EMULATOR,
            "the RetroArch AppImage's settings file is unavailable; recheck Emulator Setup",
        );
    }
    let core_library = match exact(&core.full_path, "core library") {
        Ok(path) => path,
        Err(why) => return gone(EMULATOR, why),
    };
    // Play blocks a Flatpak core kept outside the Flatpak's own data folder,
    // which its sandbox cannot see.
    if profile.profile_kind == ProfileKind::Flatpak {
        match flatpak_data_root(profile) {
            Some(root) if core_library.starts_with(&root) => {}
            _ => {
                return gone(
                    EMULATOR,
                    "the selected core is kept outside the Flatpak RetroArch's own data folder, which its sandbox cannot see",
                );
            }
        }
    }
    let mut save_folders = Vec::new();
    let mut save_folders_state = match save_uncertainty(profile) {
        Some(reason) => SaveFoldersState::CannotTell(reason),
        None => SaveFoldersState::Known,
    };
    if save_folders_state == SaveFoldersState::Known {
        for (purpose, folder_kind) in [
            (PathPurpose::Saves, SaveFolderKind::BatterySaves),
            (PathPurpose::SaveStates, SaveFolderKind::SaveStates),
        ] {
            match configured_save_directory(profile, core, purpose) {
                Ok(Some(path)) => save_folders.push(SaveFolder {
                    kind: folder_kind,
                    path,
                }),
                Ok(None) => {}
                Err(()) => {
                    save_folders_state = SaveFoldersState::CannotTell(
                        "a save folder path can't be written exactly".into(),
                    );
                }
            }
        }
    }
    if save_folders_state != SaveFoldersState::Known {
        save_folders.clear();
    }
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
        config_file: Some(config_file),
        overrides: Vec::new(),
        save_folders,
        save_folders_state,
        core: Some(core_stem.to_string()),
        core_library: Some(core_library),
        shared_with: Vec::new(),
    }))
}

/// Reads one RetroArch settings file for what can move saves: includes,
/// repeated save keys with different values, saves beside the game and
/// sorting. Returns the reason (if any) and every key seen.
fn scan_settings_file(
    file: &Path,
    what: &str,
) -> (Option<String>, std::collections::HashMap<String, String>) {
    use std::io::Read as _;
    let mut seen: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut text = String::new();
    if let Err(error) =
        std::fs::File::open(file).and_then(|file| file.take(1024 * 1024).read_to_string(&mut text))
    {
        return (
            Some(format!("RetroArch's {what} can't be read ({error})")),
            seen,
        );
    }
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with("#include") || line.starts_with("#reference") {
            return (
                Some(format!(
                    "RetroArch's {what} include other files that are not read"
                )),
                seen,
            );
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim().trim_matches('"').trim());
        if let Some(previous) = seen.insert(key.to_string(), value.to_string())
            && previous != value
            && key.contains("save")
        {
            return (
                Some(format!("RetroArch's {what} set `{key}` more than once")),
                seen,
            );
        }
    }
    for key in [
        "savefiles_in_content_dir",
        "savestates_in_content_dir",
        "sort_savefiles_enable",
        "sort_savestates_enable",
        "sort_savefiles_by_content_enable",
        "sort_savestates_by_content_enable",
    ] {
        if seen
            .get(key)
            .is_some_and(|value| !matches!(value.to_ascii_lowercase().as_str(), "false" | "0"))
        {
            return (
                Some(format!(
                    "RetroArch's {what} turn `{key}` on, so saves may go to a folder EmuWiz does not read"
                )),
                seen,
            );
        }
    }
    (None, seen)
}

/// Settings EmuWiz does not read can put saves somewhere other than the
/// configured folder: saves beside the game, sorting into per-core or
/// per-game-folder subfolders, `#include`d settings, repeated keys, and
/// per-game or per-folder override files. `Some(reason)` when any applies, or
/// when the settings cannot be read at all.
pub(super) fn save_folders_uncertainty(profile: &RetroArchProfile) -> Option<String> {
    if profile.config_file.path.lossy {
        return Some("RetroArch's settings path can't be written exactly".into());
    }
    let (reason, seen) =
        scan_settings_file(Path::new(&profile.config_file.path.display), "settings");
    if reason.is_some() {
        return reason;
    }
    // Override files other than a core's own (`config/<Core>/<Core>.cfg`) are
    // per-game or per-folder and can change any of the above.
    let mut places = vec![PathBuf::from(&profile.config_directory.path.display).join("config")];
    if let Some(folder) = seen.get("rgui_config_directory").filter(|v| !v.is_empty()) {
        places.push(PathBuf::from(folder));
    }
    for place in places {
        let Ok(folders) = std::fs::read_dir(&place) else {
            continue;
        };
        for entry in folders.flatten() {
            let folder = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if folder.is_file() {
                if name.ends_with(".cfg") {
                    return Some(
                        "RetroArch has override settings files EmuWiz does not read".into(),
                    );
                }
                continue;
            }
            let Ok(files) = std::fs::read_dir(&folder) else {
                return Some("RetroArch's override folder can't be read".into());
            };
            for file in files.flatten() {
                let file_name = file.file_name().to_string_lossy().into_owned();
                if file_name == format!("{name}.cfg") {
                    // A core's own override: read like the main settings.
                    if let (Some(reason), _) = scan_settings_file(&file.path(), "core settings") {
                        return Some(reason);
                    }
                } else if file_name.ends_with(".cfg") {
                    return Some(
                        "RetroArch has per-game or per-folder override settings EmuWiz does not read"
                            .into(),
                    );
                }
            }
        }
    }
    None
}

#[cfg(test)]
#[path = "play_installation_retroarch_tests.rs"]
mod tests;
