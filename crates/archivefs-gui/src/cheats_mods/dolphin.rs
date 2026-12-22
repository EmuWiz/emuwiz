//! Dolphin cheats go only into the Dolphin Play starts.
//!
//! Play binds one settings folder for Dolphin (with several AppImages, the
//! `User/` folder beside the chosen one, passed with `-u`). The cheat
//! profile scan adds that folder ([`DolphinPlayCopyFolders`]) and marks
//! every other folder as not the copy Play uses, so the page picks Play's
//! folder on its own and never offers another; the writers ask again right
//! before writing ([`writes_into_play_copy`]). When Play has no one copy
//! (none chosen among several, the chosen one gone, the choices
//! unreadable) nothing is written and the page offers Emulator Setup.

use std::path::Path;
use std::sync::Arc;

use archivefs_core::emulator_environment::EncodedPath;
use archivefs_core::patch_manager::{
    DolphinLocalProfile, DolphinPlayCopyFolders, DolphinProfileBlocker, DolphinProfileBlockerKind,
    DolphinProfileDiscovery,
};

use crate::emulator_setup::play_copy::{self, PlayCopy};

/// Which Dolphin Play uses, asked on a worker.
pub(crate) type DolphinCheatPlayCopy = Arc<dyn Fn() -> PlayCopy<DolphinLocalProfile> + Send + Sync>;

/// What the Dolphin cheat scan and writers ask: Play's own lookup.
#[cfg(not(test))]
pub(crate) fn dolphin_cheat_play_copy_finder() -> Option<DolphinCheatPlayCopy> {
    Some(Arc::new(play_copy::dolphin_play_copy_now))
}

/// Tests never read the player's choices: nothing is asked, and the scan
/// and writers behave as they did before. The rule itself is tested with
/// answers built from synthetic folders.
#[cfg(test)]
pub(crate) fn dolphin_cheat_play_copy_finder() -> Option<DolphinCheatPlayCopy> {
    None
}

/// The folders the scan adds for Play's copy; `None` unless Play has one.
pub(crate) fn play_copy_folders(
    play: &PlayCopy<DolphinLocalProfile>,
) -> Option<DolphinPlayCopyFolders> {
    match play {
        PlayCopy::Exact(profile, copy) => {
            Some(DolphinPlayCopyFolders::of(profile, copy.program.clone()))
        }
        _ => None,
    }
}

/// Marks every settings folder Play does not start as not usable for
/// cheats, with the reason in plain words. With no one copy Play uses,
/// every folder is marked.
pub(crate) fn keep_only_play_copy(
    discovery: &mut DolphinProfileDiscovery,
    play: &PlayCopy<DolphinLocalProfile>,
) {
    let play_folder = play.same_copy().map(|copy| copy.folder.clone());
    let reason = match &play_folder {
        Some(folder) => format!(
            "Play uses the Dolphin in {}, not this folder, so cheats are not added here. To use this one, choose it in Emulator Setup.",
            folder.display()
        ),
        None => play
            .sentence("Dolphin")
            .unwrap_or_else(|| play_copy::changed_sentence("Dolphin")),
    };
    for profile in &mut discovery.profiles {
        if play_folder.as_deref() == Some(profile.configuration_path.as_path()) {
            continue;
        }
        if profile.eligible {
            profile.eligible = false;
            profile.blockers.push(DolphinProfileBlocker {
                kind: DolphinProfileBlockerKind::NotPlayCopy,
                path: EncodedPath::from_path(&profile.configuration_path),
                detail: reason.clone(),
            });
        }
    }
}

/// The reason the scan gave when Play's copy is not among the folders
/// cheats could go to: shown with an "Open Emulator Setup" button.
pub(crate) fn not_play_copy_reason(discovery: &DolphinProfileDiscovery) -> Option<&str> {
    if discovery.profiles.iter().any(|profile| profile.eligible) {
        return None;
    }
    discovery
        .profiles
        .iter()
        .flat_map(|profile| &profile.blockers)
        .find(|blocker| blocker.kind == DolphinProfileBlockerKind::NotPlayCopy)
        .map(|blocker| blocker.detail.as_str())
}

/// Right before a Dolphin cheat write into `folder` (the folder holding
/// `GameSettings`): `Ok` only when it is the folder the Dolphin Play starts
/// uses. No finder (tests that set none): `Ok`, as before.
pub(crate) fn writes_into_play_copy(
    folder: &Path,
    find: Option<&DolphinCheatPlayCopy>,
) -> Result<(), String> {
    match find {
        Some(find) => play_copy::writes_into_play_copy("Dolphin", folder, &find()),
        None => Ok(()),
    }
}

/// An answer for tests: Play uses the Dolphin AppImage whose `User/`
/// folder is `folder`.
#[cfg(test)]
pub(crate) fn play_copy_for_test(folder: &Path) -> PlayCopy<DolphinLocalProfile> {
    use archivefs_core::launch::installation::LaunchInstallation;
    use archivefs_core::patch_manager::DolphinLocalInstallationType;
    let program = folder.with_file_name("Dolphin.AppImage");
    let profile = DolphinLocalProfile {
        profile_id: format!("dolphin:appimage:{}", folder.display()),
        installation_type: DolphinLocalInstallationType::AppImage,
        configuration_root: folder.to_path_buf(),
        data_root: folder.to_path_buf(),
        eligible: true,
        blocker: None,
        executable_candidates: Vec::new(),
        dolphin_ini_path: folder.join("Config/Dolphin.ini"),
        graphics_ini_path: folder.join("GFX.ini"),
        game_settings_path: folder.join("GameSettings"),
        textures_path: folder.join("Load/Textures"),
        memory_cards_path: folder.join("GC"),
        wii_data_path: folder.join("Wii"),
        save_states_path: folder.join("StateSaves"),
    };
    PlayCopy::Exact(
        profile,
        play_copy::SameCopy {
            folder: folder.to_path_buf(),
            program,
            launch: LaunchInstallation::AppImage {
                extract_and_run: false,
            },
            data: None,
        },
    )
}

#[cfg(test)]
#[path = "dolphin/tests.rs"]
mod tests;
