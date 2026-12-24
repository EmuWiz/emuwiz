use super::{
    Action, How, SetupGame, emulator_panel, firmware_key, firmware_panel, how_text,
    launch_check_answer, rows,
};
use crate::gui_v2::tests::lifecycle_fixture;
use archivefs_core::emulator_candidates::RetroArchCores;
use archivefs_core::emulator_lifecycle::LifecycleState::InstalledCurrent;
use eframe::egui;

fn cores(names: &[&str]) -> RetroArchCores {
    RetroArchCores {
        native: names.iter().map(|n| (*n).to_string()).collect(),
        flatpak: Default::default(),
    }
}

#[test]
fn a_new_user_with_nothing_installed_is_told_how_to_get_each_game_boy_option() {
    let found = rows("Game Boy", &[], &RetroArchCores::default());
    assert_eq!(found[0].name, "mGBA");
    assert!(matches!(found[0].how, How::Official { url } if url.contains("mgba")));
    let gambatte = found
        .iter()
        .find(|row| row.name == "RetroArch with the gambatte core")
        .unwrap();
    assert!(matches!(gambatte.how, How::RetroArchFirst { .. }));
    assert!(found.iter().all(|row| row.how != How::Ready));
}

#[test]
fn an_emulator_emuwiz_downloads_itself_points_to_the_download_section() {
    let found = rows("PS2", &[], &RetroArchCores::default());
    assert_eq!(found[0].name, "PCSX2");
    assert_eq!(found[0].how, How::DownloadBelow);
    // The panel has a button that starts that download; it carries the
    // managed id, so the emulator is already picked.
    assert_eq!(found[0].download, Some("pcsx2"));
}

#[test]
fn an_emulator_only_installed_by_hand_gets_no_download_button() {
    let found = rows("Game Boy", &[], &RetroArchCores::default());
    assert_eq!(found[0].name, "mGBA");
    assert!(found.iter().all(|row| row.download.is_none()));
}

#[test]
fn with_retroarch_installed_a_missing_core_comes_from_the_core_downloader() {
    let lifecycle = [lifecycle_fixture("RetroArch", InstalledCurrent, 1)];
    let found = rows("Game Boy", &lifecycle, &cores(&["gambatte"]));
    let by_name = |name: &str| found.iter().find(|row| row.name == name).unwrap();
    assert_eq!(by_name("RetroArch with the gambatte core").how, How::Ready);
    assert_eq!(
        by_name("RetroArch with the mgba core").how,
        How::CoreDownloader
    );
}

/// Wii U has no written order of preference, but EmuWiz starts Cemu for it.
#[test]
fn a_system_emuwiz_can_start_is_never_called_unknown() {
    let found = rows("WiiU", &[], &RetroArchCores::default());
    assert_eq!(found[0].name, "Cemu");
    assert!(matches!(found[0].how, How::Official { url } if url.contains("cemu")));
    let installed = [lifecycle_fixture("Cemu", InstalledCurrent, 1)];
    let found = rows("WiiU", &installed, &RetroArchCores::default());
    assert_eq!(found[0].how, How::Ready);
    for system in archivefs_core::launch::LAUNCH_COMPATIBILITY {
        let found = rows(system.platform_id, &[], &RetroArchCores::default());
        assert!(!found.is_empty(), "{}", system.platform_id);
        assert!(
            found.iter().all(|row| row.name != "Supported emulator"),
            "{}",
            system.platform_id
        );
    }
}

#[test]
fn an_emulator_without_a_known_download_is_a_plain_manual_install() {
    let found = rows("Atari2600", &[], &RetroArchCores::default());
    assert_eq!(found[0].name, "Stella");
    assert_eq!(found[0].how, How::Manual);
}

#[test]
fn firmware_opens_on_the_games_system_when_emuwiz_has_a_list_for_it() {
    assert_eq!(firmware_key("PSX"), Some("ps1"));
    assert_eq!(firmware_key("ps2"), Some("ps2"));
    assert_eq!(firmware_key("AtariST"), Some("atari-st"));
    assert_eq!(firmware_key("Game Boy"), None);
}

fn game() -> SetupGame {
    SetupGame {
        id: 42,
        title: "Streets of Rage 2 (USA)".into(),
        platform: "MegaDrive".into(),
    }
}

fn strings(output: &egui::FullOutput) -> String {
    fn collect(shape: &egui::Shape, out: &mut String) {
        match shape {
            egui::Shape::Text(text) => {
                out.push_str(text.galley.text());
                out.push('\n');
            }
            egui::Shape::Vec(nested) => nested.iter().for_each(|shape| collect(shape, out)),
            _ => {}
        }
    }
    let mut text = String::new();
    for clipped in &output.shapes {
        collect(&clipped.shape, &mut text);
    }
    text
}

#[test]
fn the_panel_names_the_game_and_offers_the_way_back() {
    let context = egui::Context::default();
    let found = rows("MegaDrive", &[], &RetroArchCores::default());
    let output = context.run(egui::RawInput::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            let _ = emulator_panel(ui, &game(), &found);
            let _ = firmware_panel(ui, &game());
        });
    });
    let text = strings(&output);
    for wanted in [
        "Setting up for Streets of Rage 2 (USA)",
        "Nothing that plays MegaDrive games is installed yet",
        "RetroArch with the genesis_plus_gx core",
        "Back to game",
        "Check again",
        "Firmware for Streets of Rage 2 (USA)",
    ] {
        assert!(text.contains(wanted), "missing {wanted:?}");
    }
}

#[test]
fn an_unknown_system_says_so_instead_of_listing_nothing() {
    let context = egui::Context::default();
    let mut unknown = game();
    unknown.platform = "Unknown Console".into();
    let output = context.run(egui::RawInput::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            assert_eq!(emulator_panel(ui, &unknown, &[]), None::<Action>);
        });
    });
    assert!(strings(&output).contains("does not know an emulator for Unknown Console"));
}

#[test]
fn set_up_emulator_and_check_firmware_remember_the_game_and_play_does_not() {
    use crate::gui_v2::launch_readiness_summary::ReadinessAction;
    use crate::gui_v2::native_workflows::NativeWorkflows;
    let context = egui::Context::default();
    for action in [
        ReadinessAction::SetUpEmulator,
        ReadinessAction::CheckFirmware,
    ] {
        let mut workflows = NativeWorkflows::new(context.clone());
        let _ = workflows.readiness_action_route(&context, action, 9);
        assert_eq!(workflows.setup_for_game, Some(9), "{action:?}");
    }
    let mut workflows = NativeWorkflows::new(context.clone());
    let _ = workflows.readiness_action_route(&context, ReadinessAction::OpenActivity, 9);
    assert_eq!(workflows.setup_for_game, None);
}

#[test]
fn a_core_only_in_the_other_retroarch_is_named_instead_of_sent_to_download() {
    use archivefs_core::emulator_lifecycle::{ExactBinding, LifecycleState::MultipleInstallations};
    let mut retroarch = lifecycle_fixture("RetroArch", MultipleInstallations, 2);
    retroarch.installations[0].selected = true;
    retroarch.installations[1].exact_binding = ExactBinding::FlatpakApp {
        app_id: "org.libretro.RetroArch".into(),
    };
    let cores = RetroArchCores {
        native: Default::default(),
        flatpak: ["mgba".to_string()].into(),
    };
    let found = rows("Game Boy", &[retroarch], &cores);
    let mgba = found
        .iter()
        .find(|row| row.name == "RetroArch with the mgba core")
        .unwrap();
    assert_eq!(
        mgba.how,
        How::InOtherRetroArch {
            name: "the Flatpak RetroArch"
        }
    );
}

#[test]
fn a_row_the_launch_check_cannot_start_is_never_called_installed() {
    let text = how_text(&How::FoundNotStartable);
    assert!(!text.starts_with("Installed"), "{text}");
    assert!(text.contains("can't start it for this game"), "{text}");
    // A system with no launch check of its own is never held back by it.
    let context = egui::Context::default();
    assert_eq!(launch_check_answer(&context, "PS2"), Some(true));
}

#[test]
fn the_setting_up_panel_and_the_game_cards_name_the_same_bios_kind() {
    use archivefs_core::bios_projection::usual_bios_file_kind_for_platform;
    assert_eq!(
        usual_bios_file_kind_for_platform("PS2").as_deref(),
        Some("PS2 BIOS")
    );
    // A system whose emulators differ or need nothing of the kind says none.
    assert_eq!(usual_bios_file_kind_for_platform("NES"), None);
}
