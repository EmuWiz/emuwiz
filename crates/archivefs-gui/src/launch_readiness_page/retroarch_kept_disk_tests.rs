//! The saved-disk panel under RetroArch's Play is there exactly where EmuWiz
//! keeps a saved disk for the game, and nowhere else. (It was missing for
//! every RetroArch computer system once, unnoticed.)

use std::path::Path;

use archivefs_core::emulator_environment::retroarch::{ProfileKind, ProfileRef, ProfileScope};
use archivefs_core::launch::RetroArchLaunchRequest;

fn request(platform: &str, content: &str) -> RetroArchLaunchRequest {
    RetroArchLaunchRequest {
        launch_choice: None,
        selected_content_path: Path::new(content).to_path_buf(),
        expected_platform_id: platform.into(),
        expected_game_key: "0".repeat(64),
        profile: ProfileRef {
            profile_kind: ProfileKind::Native,
            scope: ProfileScope::User,
        },
        core_stem: "core".into(),
        saturn_core_selection: None,
        expected_snapshot_evidence: None,
        expected_appimage_executable: None,
        expected_executable_binding: None,
        expected_configuration_file: None,
    }
}

#[test]
fn the_panel_is_there_where_a_saved_disk_is_kept_and_absent_elsewhere() {
    use super::retroarch_kept_disk_row as row;
    let disk = request("Sharp X68000", "/games/made-up-disk.xdf");
    assert_eq!(row(&disk), Some(disk.selected_content_path.clone()));
    let pc88 = request("NEC PC-8801", "/games/made-up-disk.d88");
    assert!(row(&pc88).is_some());
    // A cartridge console keeps no saved disk: no Reset beside its Play.
    assert_eq!(row(&request("MegaDrive", "/games/made-up.md")), None);
    // A disc image is played in place too.
    assert_eq!(row(&request("Sega Saturn", "/games/made-up.cue")), None);
}

#[test]
fn a_refused_retroarch_start_is_not_shown_as_program_text() {
    use super::{RetroArchLaunchKey, RetroArchLaunchStage, RetroArchLaunchState};
    use archivefs_core::launch::{LaunchExecutionError, LaunchSpawnError};
    let made_up = request("Commodore 64", "/games/made-up.d64");
    let state = RetroArchLaunchState {
        tracked: Some((
            RetroArchLaunchKey::from_request(&made_up),
            RetroArchLaunchStage::Failed {
                error: LaunchExecutionError::Spawn(LaunchSpawnError::Spawn(std::io::Error::other(
                    "the settings file has no entry for the saves folder",
                ))),
            },
        )),
        ..RetroArchLaunchState::default()
    };
    let shown = state.failure_detail().expect("a failure is shown");
    assert_eq!(shown, "the settings file has no entry for the saves folder");
    assert!(
        !shown.contains("Spawn(") && !shown.contains("Custom {"),
        "{shown}"
    );
}
