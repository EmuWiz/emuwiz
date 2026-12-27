use super::*;
use archivefs_core::patch_manager::{
    CheatLoadabilityIssue, CheatLoadabilityState, CheatRouteDecision, CheatRouteRequest,
    CheatRouteTarget, EmulatorProcessObservation, route_cheat_install,
};
use sha2::{Digest, Sha256};

fn app_with_game(path: &str, platform: &str) -> ArchiveFsApp {
    let mut app = app_for_operation_tests();
    if let LoadState::Ready(data) = &mut app.state {
        let mut game = record(path, MountState::Pending);
        game.identity.platform = Some(platform.to_string());
        data.records.push(game);
    }
    app
}

fn routed_target(app: &ArchiveFsApp) -> Option<CheatRouteTarget> {
    app.cheat_workflow
        .as_ref()
        .unwrap()
        .routing
        .decision
        .route()
        .map(|route| route.target.clone())
}

#[test]
fn ps3_workspace_routes_to_rpcs3_and_offers_no_retroarch_install() {
    let mut app = app_with_game("/roms/ps3.iso", "PS3");
    assert!(app.prepare_cheats_mods_workspace(PathBuf::from("/roms/ps3.iso")));
    assert_eq!(
        app.cheat_workflow.as_ref().unwrap().adapter,
        CheatEmulatorAdapter::Unsupported
    );
    assert_eq!(
        routed_target(&app),
        Some(CheatRouteTarget::standalone("rpcs3"))
    );
}

#[test]
fn ps1_workspace_honours_an_explicit_duckstation_choice() {
    // No DuckStation on this (empty, temporary) machine.
    let _env = crate::cheats_mods::duckstation_environment::test_environment::install(
        crate::cheats_mods::duckstation_environment::test_environment::TestMachine {
            duckstation: None,
            history_root: PathBuf::from("/nonexistent/history"),
            backup_root: PathBuf::from("/nonexistent/backups"),
        },
    );
    let mut app = app_with_game("/roms/ff7.chd", "PSX");
    app.cheat_emulator_selections.insert(
        PathBuf::from("/roms/ff7.chd"),
        CheatRouteTarget::standalone("duckstation"),
    );
    assert!(app.prepare_cheats_mods_workspace(PathBuf::from("/roms/ff7.chd")));
    let workflow = app.cheat_workflow.as_ref().unwrap();
    // DuckStation is routed to its own native workflow; no RetroArch workflow
    // is substituted for it.
    assert_eq!(workflow.adapter, CheatEmulatorAdapter::DuckStation);
    assert_eq!(
        routed_target(&app),
        Some(CheatRouteTarget::standalone("duckstation"))
    );
    assert_eq!(
        workflow.routing.selected_emulator,
        Some(CheatRouteTarget::standalone("duckstation"))
    );
}

#[test]
fn ps1_workspace_honours_an_explicit_retroarch_choice() {
    let mut app = app_with_game("/roms/ff7.chd", "PSX");
    app.cheat_emulator_selections.insert(
        PathBuf::from("/roms/ff7.chd"),
        CheatRouteTarget::retroarch(Some("mednafen_psx_hw")),
    );
    assert!(app.prepare_cheats_mods_workspace(PathBuf::from("/roms/ff7.chd")));
    assert_eq!(
        app.cheat_workflow.as_ref().unwrap().adapter,
        CheatEmulatorAdapter::RetroArch
    );
    assert_eq!(
        routed_target(&app),
        Some(CheatRouteTarget::retroarch(Some("mednafen_psx_hw")))
    );
}

#[test]
fn selecting_an_emulator_for_another_platform_is_refused_not_switched() {
    let mut app = app_with_game("/roms/gow.iso", "PS2");
    app.cheat_emulator_selections.insert(
        PathBuf::from("/roms/gow.iso"),
        CheatRouteTarget::standalone("duckstation"),
    );
    assert!(app.prepare_cheats_mods_workspace(PathBuf::from("/roms/gow.iso")));
    let workflow = app.cheat_workflow.as_ref().unwrap();
    assert_eq!(workflow.adapter, CheatEmulatorAdapter::Unsupported);
    assert!(matches!(
        workflow.routing.decision,
        CheatRouteDecision::Refused { .. }
    ));
    assert_eq!(
        workflow.routing.decision.choices(),
        &[CheatRouteTarget::standalone("pcsx2")]
    );
}

#[test]
fn route_panel_names_the_selected_emulator_and_its_limits() {
    let _env = crate::cheats_mods::duckstation_environment::test_environment::install(
        crate::cheats_mods::duckstation_environment::test_environment::TestMachine {
            duckstation: None,
            history_root: PathBuf::from("/nonexistent/history"),
            backup_root: PathBuf::from("/nonexistent/backups"),
        },
    );
    let mut app = app_with_game("/roms/ff7.chd", "PSX");
    app.cheat_emulator_selections.insert(
        PathBuf::from("/roms/ff7.chd"),
        CheatRouteTarget::standalone("duckstation"),
    );
    assert!(app.prepare_cheats_mods_workspace(PathBuf::from("/roms/ff7.chd")));
    let ctx = egui::Context::default();
    let output = ctx.run(egui::RawInput::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            let _ = show_cheat_route_panel(ui, app.cheat_workflow.as_mut().unwrap());
        });
    });
    for expected in [
        "DuckStation",
        "Cheats can be installed",
        "Play this game in a different emulator?",
    ] {
        assert!(rendered_text_contains(&output, expected), "{expected}");
    }
}

#[test]
fn amiga_whdload_route_shows_safe_trainer_editor_gate() {
    let mut app = app_with_game("/roms/game.adf", "Amiga");
    app.cheat_emulator_selections.insert(
        PathBuf::from("/roms/game.adf"),
        CheatRouteTarget::standalone("amiga_whdload"),
    );
    assert!(app.prepare_cheats_mods_workspace(PathBuf::from("/roms/game.adf")));
    let ctx = egui::Context::default();
    let output = ctx.run(egui::RawInput::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            let _ = show_cheat_route_panel(ui, app.cheat_workflow.as_mut().unwrap());
        });
    });
    for expected in [
        "WHDLoad Trainer / Custom Options",
        "These options come from the installed WHDLoad slave.",
        "Exact installed slave/config binding required",
        "Controls and Apply remain blocked.",
    ] {
        assert!(rendered_text_contains(&output, expected), "{expected}");
    }
}

/// A discovery as the backend returns it for a slave declaring
/// `C1:X:Infinite lives:0;C1:X:Infinite energy:1;C1:X:In-game keys:3;`, plus an
/// opaque and a malformed declaration.
fn shared_slot_discovery(
    state: archivefs_core::patch_manager::WhdloadTrainerDiscoveryState,
) -> archivefs_core::patch_manager::WhdloadTrainerDiscovery {
    use archivefs_core::patch_manager::{
        TrainerOption, TrainerOptionKind, TrainerOptionReadiness, TrainerOptionSource,
        WhdloadTrainerDiscovery, WhdloadTrainerDiscoveryState, WhdloadTrainerIdentity,
    };
    let slave = PathBuf::from("/whdload/Game/Game.slave");
    let option = |name: &str, key: &str, kind, readiness| TrainerOption {
        name: name.into(),
        description: format!("{name} description"),
        source: TrainerOptionSource {
            slave_path: slave.clone(),
            slave_sha256: "a".repeat(64),
            verified_game_identity: "amiga:fixture".into(),
            package_version: None,
        },
        custom_slot: key.split(':').next().unwrap().into(),
        selection_key: key.into(),
        kind,
        allowed_values: Vec::new(),
        current_value: None,
        current_raw_value: None,
        default_value: None,
        bit_range: None,
        provenance: "fixture".into(),
        readiness,
    };
    let ready = state == WhdloadTrainerDiscoveryState::Ready;
    WhdloadTrainerDiscovery {
        state,
        detail: "fixture detail".into(),
        slave_path: Some(slave.clone()),
        slave_sha256: Some("a".repeat(64)),
        slave_runtime_version: Some(17),
        declarations: Vec::new(),
        options: vec![
            option(
                "Infinite lives",
                "CUSTOM1:X:0",
                TrainerOptionKind::Boolean,
                TrainerOptionReadiness::Ready,
            ),
            option(
                "Infinite energy",
                "CUSTOM1:X:1",
                TrainerOptionKind::Boolean,
                TrainerOptionReadiness::Ready,
            ),
            option(
                "In-game keys",
                "CUSTOM1:X:3",
                TrainerOptionKind::Boolean,
                TrainerOptionReadiness::Ready,
            ),
            option(
                "Raw field",
                "CUSTOM5",
                TrainerOptionKind::Opaque,
                TrainerOptionReadiness::Unsupported,
            ),
            option(
                "Broken bits",
                "CUSTOM4",
                TrainerOptionKind::Boolean,
                TrainerOptionReadiness::InvalidValue,
            ),
        ],
        identity: ready.then(|| WhdloadTrainerIdentity {
            slave_path: slave,
            expected_slave_sha256: "a".repeat(64),
            verified_game_identity: "amiga:fixture".into(),
            package_version: None,
        }),
        candidates: Vec::new(),
    }
}

fn whdload_app() -> ArchiveFsApp {
    let mut app = app_with_game("/roms/game.adf", "Amiga");
    app.cheat_emulator_selections.insert(
        PathBuf::from("/roms/game.adf"),
        CheatRouteTarget::standalone("amiga_whdload"),
    );
    assert!(app.prepare_cheats_mods_workspace(PathBuf::from("/roms/game.adf")));
    app
}

/// Renders the route panel; `click` presses the n-th "Enabled" checkbox.
fn render_route(app: &mut ArchiveFsApp, click: Option<usize>) -> egui::FullOutput {
    let ctx = egui::Context::default();
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1400.0, 4000.0));
    let mut run = |events: Vec<egui::Event>, app: &mut ArchiveFsApp| {
        ctx.run(
            egui::RawInput {
                screen_rect: Some(screen),
                events,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    egui::ScrollArea::vertical()
                        .min_scrolled_height(200.0)
                        .show(ui, |ui| {
                            let _ =
                                show_cheat_route_panel(ui, app.cheat_workflow.as_mut().unwrap());
                        });
                });
            },
        )
    };
    let output = run(Vec::new(), app);
    let Some(index) = click else {
        return output;
    };
    let point = output
        .shapes
        .iter()
        .filter_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.text() == "Enabled" => {
                Some(egui::Rect::from_min_size(text.pos, text.galley.size()).center())
            }
            _ => None,
        })
        .nth(index)
        .expect("an Enabled checkbox");
    for pressed in [true, false] {
        run(
            vec![
                egui::Event::PointerMoved(point),
                egui::Event::PointerButton {
                    pos: point,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            app,
        );
    }
    run(Vec::new(), app)
}

#[test]
fn shared_slot_trainer_bits_toggle_independently_by_selection_key() {
    use archivefs_core::patch_manager::{TrainerOptionValue, WhdloadTrainerDiscoveryState};
    let mut app = whdload_app();
    app.cheat_workflow
        .as_mut()
        .unwrap()
        .whdload_editor
        .discovery = Some(shared_slot_discovery(WhdloadTrainerDiscoveryState::Ready));
    // Enable lives and energy, then disable lives again.
    render_route(&mut app, Some(0));
    render_route(&mut app, Some(1));
    let output = render_route(&mut app, Some(0));
    let selections = &app
        .cheat_workflow
        .as_ref()
        .unwrap()
        .whdload_editor
        .selections;
    let value = |key: &str| {
        selections
            .iter()
            .find(|selection| selection.custom_slot == key)
            .map(|selection| selection.value.clone())
    };
    // Keyed by selection_key, never by the bare shared slot.
    assert!(
        selections
            .iter()
            .all(|selection| selection.custom_slot != "CUSTOM1")
    );
    assert_eq!(
        value("CUSTOM1:X:0"),
        Some(None),
        "lives removed: only its bit"
    );
    assert_eq!(
        value("CUSTOM1:X:1"),
        Some(Some(TrainerOptionValue::Boolean(true))),
        "energy kept"
    );
    assert_eq!(value("CUSTOM1:X:3"), None, "keys untouched");
    // Opaque and malformed stay visible with their reasons and never record.
    for expected in [
        "Raw field",
        "This custom field uses unsupported syntax, so it can be shown but will not apply.",
        "Broken bits",
        "This declaration is malformed, so EmuWiz cannot tell which bits it owns. It will not apply.",
    ] {
        assert!(rendered_text_contains(&output, expected), "{expected}");
    }
    assert!(selections.iter().all(|selection| {
        selection.custom_slot != "CUSTOM5" && selection.custom_slot != "CUSTOM4"
    }));
    // Never claimed active at launch; Preview waits for an option file.
    assert!(rendered_text_contains(&output, archivefs_gui_launch_note()));
    assert!(rendered_text_contains(
        &output,
        crate::WHDLOAD_NO_OPTION_FILE
    ));
}

fn archivefs_gui_launch_note() -> &'static str {
    crate::WHDLOAD_LAUNCH_NOTE
}

#[test]
fn trainer_preview_follows_the_backend_gates() {
    use crate::{WHDLOAD_NO_OPTION_FILE, WHDLOAD_NOTHING_CHANGEABLE, whdload_preview_blocker};
    use archivefs_core::patch_manager::{TrainerOptionReadiness, WhdloadTrainerDiscoveryState};
    let config = PathBuf::from("/data/whdload/Game.options");
    let ready = shared_slot_discovery(WhdloadTrainerDiscoveryState::Ready);
    assert_eq!(whdload_preview_blocker(&ready, Some(&config)), None);
    assert_eq!(
        whdload_preview_blocker(&ready, None),
        Some(WHDLOAD_NO_OPTION_FILE)
    );
    let mut nothing = ready.clone();
    for option in &mut nothing.options {
        option.readiness = TrainerOptionReadiness::Unsupported;
    }
    assert_eq!(
        whdload_preview_blocker(&nothing, Some(&config)),
        Some(WHDLOAD_NOTHING_CHANGEABLE)
    );
    for state in [
        WhdloadTrainerDiscoveryState::IdentityUnverified,
        WhdloadTrainerDiscoveryState::SlaveInsideHdf,
        WhdloadTrainerDiscoveryState::AmbiguousSlaves,
    ] {
        let blocked = shared_slot_discovery(state);
        assert_eq!(
            whdload_preview_blocker(&blocked, Some(&config)),
            Some(state.plain_label()),
            "{state:?}"
        );
        // Every declaration is still listed, read-only.
        let mut app = whdload_app();
        app.cheat_workflow
            .as_mut()
            .unwrap()
            .whdload_editor
            .discovery = Some(blocked);
        let output = render_route(&mut app, None);
        assert!(rendered_text_contains(&output, state.plain_label()));
        assert!(rendered_text_contains(&output, "In-game keys"));
    }
}

fn dolphin_install_fixture(
    temp: &Path,
    activation: CheatActivationReadiness,
) -> (ArchiveFsApp, SharedApplyResult) {
    let mut app = dolphin_workflow_with_matched_identity(temp, "GAFE01");
    let game_settings = temp.join("GameSettings");
    std::fs::create_dir_all(&game_settings).unwrap();
    let bytes = b"[Gecko]\n$Infinite Health\n04123456 00000063\n";
    std::fs::write(game_settings.join("GAFE01.ini"), bytes).unwrap();
    let workflow = app.cheat_workflow.as_mut().unwrap();
    workflow.routing.decision = route_cheat_install(&CheatRouteRequest {
        platform: Some("GameCube".to_string()),
        ..Default::default()
    });
    workflow.dolphin_activation = activation;
    let mut result = successful_shared_apply_result();
    let entry = &mut result.journal.entries[0];
    entry.plan_entry.destination_root = SharedTransactionPath::from_path(&game_settings);
    entry.final_destination_digest = Some(
        Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
    );
    (app, result)
}

fn not_running(_: &CheatRouteTarget) -> EmulatorProcessObservation {
    EmulatorProcessObservation::NotRunning
}

#[test]
fn dolphin_install_with_cheats_enabled_is_ready_and_leaves_the_journal_untouched() {
    let temp = tempfile::tempdir().unwrap();
    let (app, result) = dolphin_install_fixture(temp.path(), CheatActivationReadiness::Enabled);
    let journal_before = result.journal.clone();
    let journal_path_before = result.journal_path.clone();
    let report = cheat_install_loadability(
        app.cheat_workflow.as_ref().unwrap(),
        &app.emulator_readiness,
        &result,
        not_running,
    )
    .unwrap();
    assert!(report.file_installed);
    assert_eq!(
        report.state,
        CheatLoadabilityState::LoadableVerifiedByConfig
    );
    assert_eq!(report.headline(), "Installed and ready.");
    // Loadability is read-only: the transaction/history record is unchanged.
    assert_eq!(result.journal, journal_before);
    assert_eq!(result.journal_path, journal_path_before);
}

#[test]
fn dolphin_install_with_cheats_disabled_is_not_reported_as_ready() {
    let temp = tempfile::tempdir().unwrap();
    let (app, result) = dolphin_install_fixture(temp.path(), CheatActivationReadiness::Disabled);
    let report = cheat_install_loadability(
        app.cheat_workflow.as_ref().unwrap(),
        &app.emulator_readiness,
        &result,
        not_running,
    )
    .unwrap();
    assert!(report.file_installed);
    assert_eq!(report.state, CheatLoadabilityState::EmulatorCheatsDisabled);
    let ctx = egui::Context::default();
    let output = ctx.run(egui::RawInput::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            show_cheat_loadability(ui, &report);
        });
    });
    for expected in [
        "Installed file:",
        "Yes, bytes verified",
        "Selected emulator will load it:",
        "Installed, but cheats are disabled in the selected emulator.",
    ] {
        assert!(rendered_text_contains(&output, expected), "{expected}");
    }
}

#[test]
fn dolphin_install_while_emulator_runs_requires_restart() {
    let temp = tempfile::tempdir().unwrap();
    let (app, result) = dolphin_install_fixture(temp.path(), CheatActivationReadiness::Enabled);
    let report = cheat_install_loadability(
        app.cheat_workflow.as_ref().unwrap(),
        &app.emulator_readiness,
        &result,
        |_| EmulatorProcessObservation::Running,
    )
    .unwrap();
    assert_eq!(report.state, CheatLoadabilityState::RestartRequired);
}

#[test]
fn install_outside_the_profile_game_settings_is_path_not_observed() {
    let temp = tempfile::tempdir().unwrap();
    let (app, mut result) = dolphin_install_fixture(temp.path(), CheatActivationReadiness::Enabled);
    let elsewhere = temp.path().join("Elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::copy(
        temp.path().join("GameSettings/GAFE01.ini"),
        elsewhere.join("GAFE01.ini"),
    )
    .unwrap();
    result.journal.entries[0].plan_entry.destination_root =
        SharedTransactionPath::from_path(&elsewhere);
    let report = cheat_install_loadability(
        app.cheat_workflow.as_ref().unwrap(),
        &app.emulator_readiness,
        &result,
        not_running,
    )
    .unwrap();
    assert!(report.file_installed);
    assert_eq!(report.state, CheatLoadabilityState::PathNotObserved);
    assert!(matches!(
        report.issues[0],
        CheatLoadabilityIssue::DestinationOutsideEmulatorDirectory { .. }
    ));
}

#[test]
fn retroarch_install_without_a_known_core_is_ambiguous() {
    let temp = tempfile::tempdir().unwrap();
    let (mut app, result) = dolphin_install_fixture(temp.path(), CheatActivationReadiness::Enabled);
    let workflow = app.cheat_workflow.as_mut().unwrap();
    workflow.adapter = CheatEmulatorAdapter::RetroArch;
    workflow.routing.decision = route_cheat_install(&CheatRouteRequest {
        platform: Some("MegaDrive".to_string()),
        ..Default::default()
    });
    let report = cheat_install_loadability(
        app.cheat_workflow.as_ref().unwrap(),
        &app.emulator_readiness,
        &result,
        not_running,
    )
    .unwrap();
    assert_eq!(report.retroarch_core, None);
    assert_eq!(report.state, CheatLoadabilityState::AmbiguousProfile);
    assert!(
        report
            .issues
            .contains(&CheatLoadabilityIssue::RetroArchCoreUnknown)
    );
}

#[test]
fn beginner_result_separates_file_install_from_loadability() {
    let temp = tempfile::tempdir().unwrap();
    let (app, result) = dolphin_install_fixture(temp.path(), CheatActivationReadiness::Enabled);
    let report = cheat_install_loadability(
        app.cheat_workflow.as_ref().unwrap(),
        &app.emulator_readiness,
        &result,
        not_running,
    )
    .unwrap();
    let ctx = egui::Context::default();
    let output = ctx.run(egui::RawInput::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            let _ = show_beginner_install_result(ui, &result, Some(&report));
        });
    });
    for expected in [
        "Files installed",
        "Selected emulator:",
        "Dolphin",
        "Yes, verified from its settings",
        "Undo installation",
    ] {
        assert!(rendered_text_contains(&output, expected), "{expected}");
    }
    assert!(!rendered_text_contains(&output, "executed"));
}

#[test]
fn whdload_runtime_status_distinguishes_support_from_saved_choices() {
    use archivefs_core::patch_manager::AmigaEmulatorKind;
    for emulator in [AmigaEmulatorKind::FsUae, AmigaEmulatorKind::Amiberry] {
        let ctx = egui::Context::default();
        let output = ctx.run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                crate::cheats_mods::whdload_trainer_flow::show_launch_status(ui, Some(emulator));
            });
        });
        let expected_route = match emulator {
            AmigaEmulatorKind::FsUae => "authorized EmuWiz WHDLoad boot sequence",
            AmigaEmulatorKind::Amiberry => "CUSTOM trainer launch unsupported",
        };
        assert!(rendered_text_contains(&output, expected_route));
        assert!(rendered_text_contains(
            &output,
            "Saving choices alone does not prove gameplay activation"
        ));
        if emulator == AmigaEmulatorKind::FsUae {
            assert!(rendered_text_contains(&output, "gameplay NOT CONFIRMED"));
        }
        assert!(!rendered_text_contains(
            &output,
            "EmuWiz saved CUSTOM options passed into launch: none."
        ));
        assert!(!rendered_text_contains(
            &output,
            "Enable trainers at launch"
        ));
    }
}

#[test]
fn arcade_workspace_with_mame_selected_offers_no_cheat_apply() {
    let mut app = app_with_game("/roms/pacman.zip", "Arcade");
    app.cheat_emulator_selections.insert(
        PathBuf::from("/roms/pacman.zip"),
        CheatRouteTarget::standalone("mame"),
    );
    assert!(app.prepare_cheats_mods_workspace(PathBuf::from("/roms/pacman.zip")));
    let workflow = app.cheat_workflow.as_ref().unwrap();
    assert_eq!(workflow.adapter, CheatEmulatorAdapter::Unsupported);
    let decision = &workflow.routing.decision;
    let route = decision.route().expect("MAME stays the routed emulator");
    assert_eq!(route.target, CheatRouteTarget::standalone("mame"));
    assert!(!route.can_apply());
    assert!(decision.applicable_target().is_none());
    assert_eq!(
        cheat_adapter_for_decision(decision),
        CheatEmulatorAdapter::Unsupported
    );
    assert!(!decision.headline().contains("will be installed"));
    assert_eq!(
        crate::cheats_mods::cheat_route_choice_label(&CheatRouteTarget::standalone("mame")),
        "Use MAME (no permanent install; launch-time cheats in Playing Library)"
    );
    assert_eq!(
        decision.headline(),
        archivefs_core::patch_manager::MAME_CHEAT_ROUTE_HEADLINE
    );
}

#[test]
fn mame_cheat_messages_separate_launch_time_use_from_installation() {
    let note = crate::cheats_mods::MAME_CHEAT_APPLY_UNAVAILABLE;
    // No permanent install in Cheats & Mods.
    assert!(note.contains("no Apply for MAME"));
    assert!(note.contains("nothing is written to MAME's cheat folder"));
    // Launch-time use lives in the Playing Library, for one launch only.
    assert!(note.contains("Playing Library"));
    assert!(note.contains("for that launch only"));
    // Activation is never promised.
    assert!(note.contains("cannot confirm that a selected cheat activates"));
    let headline = archivefs_core::patch_manager::MAME_CHEAT_ROUTE_HEADLINE;
    for text in [note, headline] {
        assert!(!text.contains("rollback contract"), "{text}");
        assert!(!text.contains("will be installed"), "{text}");
    }
}

#[test]
fn installable_emulator_choices_keep_their_plain_labels() {
    for (adapter, name) in [("duckstation", "DuckStation"), ("pcsx2", "PCSX2")] {
        assert_eq!(
            crate::cheats_mods::cheat_route_choice_label(&CheatRouteTarget::standalone(adapter)),
            format!("Use {name}")
        );
    }
    assert_eq!(
        crate::cheats_mods::cheat_route_choice_label(&CheatRouteTarget::standalone("mgba")),
        "Use mGBA"
    );
}

#[test]
fn arcade_workspace_without_a_choice_never_picks_an_emulator() {
    // No saved or explicit choice and no standalone emulator detected:
    // RetroArch is not assumed.
    let mut app = app_with_game("/roms/sf2.zip", "Arcade");
    assert!(app.prepare_cheats_mods_workspace(PathBuf::from("/roms/sf2.zip")));
    let workflow = app.cheat_workflow.as_ref().unwrap();
    assert!(matches!(
        workflow.routing.decision,
        CheatRouteDecision::Ambiguous { .. }
    ));
    assert!(workflow.routing.decision.applicable_target().is_none());
    assert_eq!(workflow.adapter, CheatEmulatorAdapter::Unsupported);
    let choices = workflow.routing.decision.choices();
    assert!(choices.contains(&CheatRouteTarget::standalone("mame")));
    assert!(choices.contains(&CheatRouteTarget::standalone("fbneo")));
    let note = crate::cheats_mods::ARCADE_CHOOSE_EMULATOR_NOTE;
    assert!(note.contains("does not assume RetroArch"));
    assert!(note.contains("exact cheat file destination"));
    // Without a routed target, Review/Apply refuse.
    assert!(!app.revalidate_cheat_target());
}

fn arcade_app_with_retroarch_choice() -> ArchiveFsApp {
    let mut app = app_with_game("/roms/sf2.zip", "Arcade");
    app.cheat_emulator_selections.insert(
        PathBuf::from("/roms/sf2.zip"),
        CheatRouteTarget::retroarch(Some("fbneo")),
    );
    assert!(app.prepare_cheats_mods_workspace(PathBuf::from("/roms/sf2.zip")));
    app
}

#[test]
fn arcade_explicit_retroarch_choice_keeps_the_install_route() {
    let mut app = arcade_app_with_retroarch_choice();
    let workflow = app.cheat_workflow.as_ref().unwrap();
    assert_eq!(workflow.adapter, CheatEmulatorAdapter::RetroArch);
    assert_eq!(
        workflow.routing.decision.applicable_target(),
        Some(&CheatRouteTarget::retroarch(Some("fbneo")))
    );
    assert!(app.revalidate_cheat_target());
}

#[test]
fn arcade_changed_or_cancelled_choice_blocks_review_and_apply() {
    for changed in [Some(CheatRouteTarget::standalone("mame")), None] {
        let mut app = arcade_app_with_retroarch_choice();
        // The choice changes after the workflow (and any preview) was built.
        match &changed {
            Some(target) => {
                app.cheat_emulator_selections
                    .insert(PathBuf::from("/roms/sf2.zip"), target.clone());
            }
            None => {
                app.cheat_emulator_selections
                    .remove(&PathBuf::from("/roms/sf2.zip"));
            }
        }
        app.review_cheat_apply();
        app.start_cheat_apply(egui::Context::default());
        let workflow = app.cheat_workflow.as_ref().unwrap();
        assert!(matches!(workflow.transaction, CheatTransactionState::Idle));
        assert_eq!(
            workflow.transaction_notice.as_deref(),
            Some(crate::cheats_mods::ARCADE_TARGET_CHANGED),
            "{changed:?}"
        );
    }
}

#[test]
fn non_arcade_review_is_not_gated_by_the_arcade_check() {
    let mut app = app_with_game("/roms/ps3.iso", "PS3");
    assert!(app.prepare_cheats_mods_workspace(PathBuf::from("/roms/ps3.iso")));
    assert!(app.revalidate_cheat_target());
}

#[test]
fn arcade_retroarch_without_an_identified_core_cannot_install() {
    let mut app = app_with_game("/roms/sf2.zip", "Arcade");
    app.cheat_emulator_selections.insert(
        PathBuf::from("/roms/sf2.zip"),
        CheatRouteTarget::retroarch(None),
    );
    assert!(app.prepare_cheats_mods_workspace(PathBuf::from("/roms/sf2.zip")));
    app.review_cheat_apply();
    let workflow = app.cheat_workflow.as_ref().unwrap();
    assert!(matches!(workflow.transaction, CheatTransactionState::Idle));
    assert_eq!(
        workflow.transaction_notice.as_deref(),
        Some(crate::cheats_mods::ARCADE_CORE_REQUIRED)
    );
}

#[test]
fn arcade_standalone_fbneo_choice_is_refused_and_named_clearly() {
    let mut app = app_with_game("/roms/sf2.zip", "Arcade");
    app.cheat_emulator_selections.insert(
        PathBuf::from("/roms/sf2.zip"),
        CheatRouteTarget::standalone("fbneo"),
    );
    assert!(app.prepare_cheats_mods_workspace(PathBuf::from("/roms/sf2.zip")));
    let workflow = app.cheat_workflow.as_ref().unwrap();
    assert_eq!(workflow.adapter, CheatEmulatorAdapter::Unsupported);
    assert_eq!(
        workflow.routing.decision.headline(),
        archivefs_core::patch_manager::FBNEO_STANDALONE_CHEAT_ROUTE_HEADLINE
    );
    assert_eq!(
        crate::cheats_mods::cheat_route_choice_label(&CheatRouteTarget::standalone("fbneo")),
        "Use FBNeo (standalone) (cheats cannot be installed)"
    );
    assert_eq!(
        crate::cheats_mods::cheat_route_choice_label(&CheatRouteTarget::retroarch(Some("fbneo"))),
        "Use RetroArch (fbneo)"
    );
    let note = crate::cheats_mods::ARCADE_CHOOSE_EMULATOR_NOTE;
    assert!(note.contains("standalone FBNeo and standalone MAME cannot receive installed cheats"));
    assert!(note.contains("Playing Library can prepare MAME cheats for a single launch"));
}

fn app_with_retroarch_choice(path: &str, platform: &str, core: &str) -> ArchiveFsApp {
    let mut app = app_with_game(path, platform);
    app.cheat_emulator_selections
        .insert(PathBuf::from(path), CheatRouteTarget::retroarch(Some(core)));
    assert!(app.prepare_cheats_mods_workspace(PathBuf::from(path)));
    assert_eq!(
        app.cheat_workflow.as_ref().unwrap().adapter,
        CheatEmulatorAdapter::RetroArch
    );
    app
}

#[test]
fn unchanged_target_keeps_review_available_on_every_platform() {
    for (path, platform, core) in [
        ("/roms/chrono.sfc", "SNES", "snes9x"),
        ("/roms/ff7.chd", "PSX", "pcsx_rearmed"),
    ] {
        let mut app = app_with_retroarch_choice(path, platform, core);
        let workflow = app.cheat_workflow.as_ref().unwrap();
        assert!(app.cheat_route_target_is_current(workflow), "{platform}");
        assert!(app.revalidate_cheat_target(), "{platform}");
        assert!(
            app.cheat_workflow
                .as_ref()
                .unwrap()
                .transaction_notice
                .is_none(),
            "{platform}: nothing cancelled without a change"
        );
    }
}

#[test]
fn changed_emulator_or_core_blocks_review_and_apply_on_every_platform() {
    // (path, platform, built core, changed choice)
    let cases = [
        // Emulator change: RetroArch -> standalone DuckStation.
        (
            "/roms/ff7.chd",
            "PSX",
            "pcsx_rearmed",
            Some(CheatRouteTarget::standalone("duckstation")),
        ),
        // Core change within RetroArch.
        (
            "/roms/ff7.chd",
            "PSX",
            "pcsx_rearmed",
            Some(CheatRouteTarget::retroarch(Some("mednafen_psx_hw"))),
        ),
        // Choice cleared (the SNES fallback no longer names this core).
        ("/roms/chrono.sfc", "SNES", "snes9x", None),
    ];
    for (path, platform, core, changed) in cases {
        let mut app = app_with_retroarch_choice(path, platform, core);
        match &changed {
            Some(target) => {
                app.cheat_emulator_selections
                    .insert(PathBuf::from(path), target.clone());
            }
            None => {
                app.cheat_emulator_selections.remove(&PathBuf::from(path));
            }
        }
        let workflow = app.cheat_workflow.as_ref().unwrap();
        assert!(
            !app.cheat_route_target_is_current(workflow),
            "{platform} {changed:?}"
        );
        app.review_cheat_apply();
        app.start_cheat_apply(egui::Context::default());
        let workflow = app.cheat_workflow.as_ref().unwrap();
        assert!(matches!(workflow.transaction, CheatTransactionState::Idle));
        assert_eq!(
            workflow.transaction_notice.as_deref(),
            Some(crate::cheats_mods::CHEAT_TARGET_CHANGED),
            "{platform} {changed:?}"
        );
    }
}

#[test]
fn local_preview_platforms_without_a_routed_target_are_not_blocked() {
    // mGBA/melonDS/RPCS3 workflows have no routed install target here; the
    // stale-target check must not refuse their own flows.
    let mut app = app_with_game("/roms/ps3.iso", "PS3");
    assert!(app.prepare_cheats_mods_workspace(PathBuf::from("/roms/ps3.iso")));
    let workflow = app.cheat_workflow.as_ref().unwrap();
    assert!(app.cheat_route_target_is_current(workflow));
    assert!(app.revalidate_cheat_target());
}

#[test]
fn classic_reconcile_rebuilds_for_a_changed_target_and_leaves_a_current_one_alone() {
    let ctx = egui::Context::default();
    let path = "/roms/ff7.chd";
    let mut app = crate::tests::app_with_cheat_game(path, "PSX");
    app.view = MainView::CheatsMods;
    app.cheat_emulator_selections.insert(
        PathBuf::from(path),
        CheatRouteTarget::retroarch(Some("pcsx_rearmed")),
    );
    app.reconcile_cheats_mods_context(&ctx);
    assert_eq!(
        routed_target(&app),
        Some(CheatRouteTarget::retroarch(Some("pcsx_rearmed")))
    );
    app.cheat_workflow.as_mut().unwrap().transaction_notice = Some("marker".into());
    app.reconcile_cheats_mods_context(&ctx);
    assert_eq!(
        app.cheat_workflow
            .as_ref()
            .unwrap()
            .transaction_notice
            .as_deref(),
        Some("marker"),
        "a current target must not be rebuilt"
    );
    app.cheat_emulator_selections.insert(
        PathBuf::from(path),
        CheatRouteTarget::retroarch(Some("mednafen_psx_hw")),
    );
    app.reconcile_cheats_mods_context(&ctx);
    let workflow = app.cheat_workflow.as_ref().unwrap();
    assert_eq!(
        routed_target(&app),
        Some(CheatRouteTarget::retroarch(Some("mednafen_psx_hw")))
    );
    assert_eq!(
        workflow.transaction_notice.as_deref(),
        Some(crate::cheats_mods::CHEAT_TARGET_REFRESHED)
    );
    assert!(app.revalidate_cheat_target());
}

#[test]
fn refused_revalidation_leaves_an_applying_transaction_alone() {
    let mut app = arcade_app_with_retroarch_choice();
    let (_sender, receiver) = std::sync::mpsc::channel();
    let key = {
        let workflow = app.cheat_workflow.as_ref().unwrap();
        crate::cheats_mods::CheatPreviewRequestKey {
            archive_path: workflow.archive_path.clone(),
            platform: workflow.platform.clone(),
            adapter: workflow.adapter,
            profile_id: None,
            source_mode: crate::cheats_mods::CheatSourceMode::ExistingRetroArchLibrary,
            source_id: None,
            snapshot_id: None,
        }
    };
    app.cheat_workflow.as_mut().unwrap().transaction = CheatTransactionState::Applying {
        key: key.clone(),
        receiver,
    };
    // The routed target changes while the apply is in flight.
    app.cheat_emulator_selections
        .remove(&PathBuf::from("/roms/sf2.zip"));
    assert!(!app.revalidate_cheat_target());
    let workflow = app.cheat_workflow.as_ref().unwrap();
    assert!(
        matches!(
            &workflow.transaction,
            CheatTransactionState::Applying { key: kept, .. } if *kept == key
        ),
        "an apply already in flight must keep its state and receiver"
    );
    assert_eq!(
        workflow.transaction_notice.as_deref(),
        Some(crate::cheats_mods::ARCADE_TARGET_CHANGED)
    );
}

/// A PlayStation game whose RetroArch has one core and this cheat folder.
fn app_with_core_and_cheats(cheats: &std::path::Path) -> ArchiveFsApp {
    let mut app = app_with_game("/roms/ff7.chd", "PSX");
    let mut profile = crate::tests::cheat_profile("native-user", true);
    profile.cheat_destination_root = Some(EncodedPath::from_path(cheats));
    let mut discovery = crate::tests::cheat_discovery(vec![profile]);
    discovery.environment = crate::launch_readiness_page::tests::multidisc::environment(&["chd"]);
    app.emulator_readiness.retroarch_profiles = RetroArchProfilesState::Ready(discovery);
    app
}

/// Cheats & Mods, from the chosen cheats to the file: the player's own cheat
/// stays and the folder is the one the core names, not the core's file name.
#[test]
fn cheats_and_mods_adds_to_the_players_own_retroarch_cheats() {
    let dir = tempfile::tempdir().unwrap();
    let cheats = dir.path().join("cheats");
    let file = cheats.join("Beetle PSX HW/ff7.cht");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let mine = "cheats = 1\ncheat0_desc = \"Mine\"\ncheat0_code = \"CC\"\n\
                cheat0_enable = true\n";
    std::fs::write(&file, mine).unwrap();
    let mut app = app_with_core_and_cheats(&cheats);
    app.cheat_emulator_selections.insert(
        PathBuf::from("/roms/ff7.chd"),
        CheatRouteTarget::retroarch(Some("mednafen_psx_hw")),
    );
    assert!(app.prepare_cheats_mods_workspace(PathBuf::from("/roms/ff7.chd")));
    crate::tests::workflow_at_cheat_selection_stage(&mut app);
    let workflow = app.cheat_workflow.as_mut().unwrap();
    workflow.selected_profile_id = Some("native-user".into());
    workflow.add_to_retroarch.test_place = Some(crate::cheats_mods::add_to_retroarch::Place {
        data_dir: dir.path().join("data"),
        own_name: |core| {
            assert!(core.ends_with("mednafen_psx_hw_libretro.so"));
            Ok("Beetle PSX HW".into())
        },
        idle: |_| Ok(()),
        plays: |_| Ok(()),
    });
    let ctx = egui::Context::default();
    app.start_generated_cheat_preview(ctx.clone());
    let add = &mut app.cheat_workflow.as_mut().unwrap().add_to_retroarch;
    add.settle();
    assert!(add.is_ready(), "{:?}", add.said());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), mine);
    app.start_cheat_apply(ctx);
    let add = &mut app.cheat_workflow.as_mut().unwrap().add_to_retroarch;
    add.settle();
    assert!(add.is_added(), "{:?}", add.said());
    let both = std::fs::read_to_string(&file).unwrap();
    assert!(
        both.contains("\"Mine\"") && both.contains("\"AA\"") && !both.contains("\"BB\""),
        "{both}"
    );
    assert!(!cheats.join("mednafen_psx_hw").exists());
}

/// The catalogue route: the RetroArch chosen here is not the one Play uses.
#[test]
fn catalogue_cheats_are_refused_for_a_retroarch_play_does_not_use() {
    let dir = tempfile::tempdir().unwrap();
    let cheats = dir.path().join("cheats");
    std::fs::create_dir_all(&cheats).unwrap();
    let mut app = app_with_core_and_cheats(&cheats);
    app.cheat_emulator_selections.insert(
        PathBuf::from("/roms/ff7.chd"),
        CheatRouteTarget::retroarch(Some("mednafen_psx_hw")),
    );
    assert!(app.prepare_cheats_mods_workspace(PathBuf::from("/roms/ff7.chd")));
    crate::tests::workflow_at_cheat_selection_stage(&mut app);
    let workflow = app.cheat_workflow.as_mut().unwrap();
    workflow.selected_profile_id = Some("native-user".into());
    workflow.add_to_retroarch.test_place = Some(crate::cheats_mods::add_to_retroarch::Place {
        data_dir: dir.path().join("data"),
        own_name: |_| Ok("Beetle PSX HW".into()),
        idle: |_| Ok(()),
        plays: |_| Err("Play starts another copy".into()),
    });
    app.start_generated_cheat_preview(egui::Context::default());
    let add = &mut app.cheat_workflow.as_mut().unwrap().add_to_retroarch;
    add.settle();
    assert_eq!(add.said(), Some(&Err("Play starts another copy".into())));
    assert_eq!(std::fs::read_dir(&cheats).unwrap().count(), 0);
}

/// Opened before RetroArch was looked at, the page had no cores to offer and
/// stayed that way after the scan had found them.
#[test]
fn the_page_offers_the_cores_once_retroarch_has_been_scanned() {
    let dir = tempfile::tempdir().unwrap();
    let path = PathBuf::from("/roms/ff7.chd");
    let mut app = app_with_core_and_cheats(dir.path());
    let found = std::mem::replace(
        &mut app.emulator_readiness.retroarch_profiles,
        RetroArchProfilesState::NotScanned,
    );
    app.cheat_emulator_selections
        .insert(path.clone(), CheatRouteTarget::retroarch(None));
    assert!(app.prepare_cheats_mods_workspace(path));
    assert_eq!(routed_target(&app), Some(CheatRouteTarget::retroarch(None)));
    let RetroArchProfilesState::Ready(mut discovery) = found else {
        unreachable!()
    };
    let cores = &mut discovery.environment.profiles[0].cores;
    let mut other = cores[0].clone();
    other.core_stem = "pcsx_rearmed".into();
    cores.push(other);
    app.emulator_readiness.retroarch_profiles = RetroArchProfilesState::Ready(discovery);
    let ctx = egui::Context::default();
    let refreshed = (0..200).any(|_| {
        std::thread::sleep(std::time::Duration::from_millis(10));
        app.refresh_cheat_workflow_after_target_change(&ctx, None)
    });
    assert!(refreshed);
    let workflow = app.cheat_workflow.as_ref().unwrap();
    let offered = &workflow.routing.decision.route().unwrap().alternatives;
    assert!(
        offered.contains(&CheatRouteTarget::retroarch(Some("pcsx_rearmed"))),
        "{offered:?}"
    );
    // Nothing the player had seen or chosen changed, so nothing is said.
    assert_eq!(workflow.transaction_notice, None);
    assert!(!app.refresh_cheat_workflow_after_target_change(&ctx, None));
}

/// With the catalogue fetched, neither way of looking at RetroArch cheats
/// prepares a whole catalogue file to install.
#[test]
fn no_retroarch_page_prepares_a_whole_catalogue_file() {
    use crate::cheats_mods::{CheatSourceMode, CheatStepResource};
    let dir = tempfile::tempdir().unwrap();
    let path = PathBuf::from("/roms/ff7.chd");
    let mut app = app_with_core_and_cheats(dir.path());
    app.cheat_emulator_selections.insert(
        path.clone(),
        CheatRouteTarget::retroarch(Some("mednafen_psx_hw")),
    );
    assert!(app.prepare_cheats_mods_workspace(path));
    for mode in [
        CheatSourceMode::ExistingRetroArchLibrary,
        CheatSourceMode::ArchiveFsTrustedCatalogue,
    ] {
        let workflow = app.cheat_workflow.as_mut().unwrap();
        workflow.selected_profile_id = Some("native-user".into());
        workflow.source_mode = mode;
        workflow.source_fetch = CheatStepResource::Ready(crate::tests::cheat_fetch_result_for(
            "source-a",
            archivefs_core::patch_manager::CheatSourceFetchStatus::OfflineReused,
        ));
        app.start_cheat_preview(egui::Context::default());
        let workflow = app.cheat_workflow.as_ref().unwrap();
        assert!(matches!(workflow.preview, CheatStepResource::NotLoaded));
        assert!(workflow.preview_request.is_none());
    }
}
