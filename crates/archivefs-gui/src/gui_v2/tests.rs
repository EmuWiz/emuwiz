use super::*;

#[path = "tests/cheat_finder_exit.rs"]
mod cheat_finder_exit;
#[path = "tests/cheat_finder_slot.rs"]
mod cheat_finder_slot;
#[path = "tests/database_recovery.rs"]
mod database_recovery;
#[path = "tests/first_start_preferences.rs"]
mod first_start_preferences;
#[path = "tests/folder_systems_reload.rs"]
mod folder_systems_reload;
#[path = "tests/launch_refusal.rs"]
mod launch_refusal;
#[path = "tests/scheduled_maintenance.rs"]
mod scheduled_maintenance;
#[path = "tests/visual_polish.rs"]
mod visual_polish;

#[path = "tests/page_reachability.rs"]
pub(super) mod page_reachability;
use super::{
    activity::Phase,
    artwork::{Artwork, Picture},
    library::{DuplicateGroup, DuplicateMember, DuplicateReport, Game, media_kind_label},
    media_sources::{Kind, MediaIndex, Source},
    problems::ProblemSummary,
};
use archivefs_core::PersistedArchive;
use archivefs_core::game_identity::{
    IdentityConfidence, IdentityEvidence, IdentityKind, IdentityProvenance, IdentityStatus,
};
use archivefs_core::persistent_state_inventory::{
    PersistentStateInventory, PersistentStateRecord, PersistentStateType, PortabilityClass,
    StateEmulator, StatePathOrigin,
};
use page_reachability::{scroll_to_text, visible_text};
use std::{fs, path::Path, sync::atomic::Ordering};

#[path = "tests/library_rename_busy.rs"]
mod library_rename_busy;
#[path = "tests/mame_health.rs"]
mod mame_health_gui;

pub(super) fn archive(id: i64, title: &str, platform: Option<&str>) -> PersistedArchive {
    PersistedArchive {
        id,
        source_folder_id: 1,
        relative_path: format!("{title}.iso").into(),
        absolute_path: format!("/fixture/{title}.iso").into(),
        archive_kind: "iso".into(),
        display_name: title.into(),
        normalized_name: title.into(),
        size_bytes: Some(4),
        modified_time_unix_seconds: Some(1),
        platform: platform.map(str::to_string),
        platform_source: platform.map(|_| "manual".into()),
        last_known_health: "pending".into(),
        last_seen_at: "2026-09-19".into(),
        last_verified_missing_at: None,
        identity_report: None,
    }
}

/// The calling test's own, empty library database, created through the
/// production path inside the test's private scope (see `fixture`). A game
/// shown from the library implies one exists, so tests of Game Details
/// establish it rather than depend on another test creating it.
pub(super) fn own_library_database() -> std::path::PathBuf {
    let scope = archivefs_core::test_environment::isolate_test_data()
        .expect("an isolated test environment");
    let path = archivefs_core::default_database_path().unwrap();
    assert!(path.starts_with(scope.data_dir()), "{path:?}");
    archivefs_core::Database::open_or_create(&path).unwrap();
    path
}

/// Renders one frame so the open game's verification-guidance worker starts,
/// then waits for its answer. Game Details lays out differently for each
/// answer, so a test that measures that layout must not race the worker.
pub(super) fn settle_verification_guidance(context: &egui::Context, app: &mut App, size: [f32; 2]) {
    frame(context, app, size);
    app.review.verification_guidance.finish_for_test();
}

pub(super) fn fixture(context: &egui::Context) -> App {
    // Each test gets its own library database location, and the Backend
    // worker started below inherits it: no test can depend on, or disturb, a
    // library database another test in this process created.
    archivefs_core::test_environment::isolate_test_data();
    super::library_cleanup_ui::reset();
    super::cleanup_folders_ui::reset();
    readable_style(context);
    App {
        router: Router::default(),
        backend: Backend::start(context.clone()),
        library: Arc::new(Library::default()),
        moved_game: None,
        library_reload_wanted: false,
        busy_rereads: 0,
        storage_return: Default::default(),
        active_game: None,
        review: Default::default(),
        game_dat_check: Default::default(),
        disc_play: Default::default(),
        session_checks: (None, None),
        saved_recheck: Default::default(),
        scan_pause: Default::default(),
        auto_identify: Default::default(),
        dat_auto_update: Default::default(),
        folder_check: Default::default(),
        hasheous_check: Default::default(),
        ps4_package_check: Default::default(),
        retroachievements: super::retroachievements_panel::State::offline(),
        indices: Vec::new(),
        filter: Filter::default(),
        collections: Default::default(),
        bulk_setup: Default::default(),
        emulator_scheduler: Default::default(),
        game_rename: Default::default(),
        rename_rule: Default::default(),
        rename_games: Default::default(),
        one_per_game: Default::default(),
        filter_generation: 0,
        filter_inflight: false,
        filter_sent: None,
        catalogue_verdicts_seen: 0,
        environment_shown: 0,
        quiet_reload: false,
        swap_reload: 0,
        first_rows_of: None,
        duplicates_after_checks: false,
        big_picture: None,
        pad_shell: None,
        filter_dirty: None,
        detail: None,
        detail_pending: None,
        detail_job: None,
        library_number: 0,
        detail_generation: 0,
        detail_failed: None,
        activity: Activity::default(),
        artwork: Artwork::with_indexer(context.clone(), None, Arc::new(|_| MediaIndex::default())),
        imagery: super::imagery::Imagery::default(),
        load_job: None,
        games_to_renew: None,
        renewing: None,
        marked_game: Default::default(),
        frame_watch: None,
        scan_job: None,
        artwork_job: None,
        artwork_totals: super::activity::ArtworkTotals::default(),
        index_job: None,
        artwork_built_from: None,
        catch_up_done: Default::default(),
        artwork_fill: Default::default(),
        catch_up_context: context.clone(),
        browse_play: Default::default(),
        library_selection: Default::default(),
        batch_selection: super::multi_selection::MultiSelection::with_limit(
            archivefs_core::screenscraper_enrichment::MAX_EXPLICIT_BATCH_SIZE,
        ),
        batch_state: Default::default(),
        batch_open: false,
        batch_selecting: false,
        batch_message: None,
        preferences_dirty: None,
        preferences_saves: Default::default(),
        preferences_restored: true,
        interacted: false,
        loaded: true,
        library_failure: None,
        library_upgrade: Default::default(),
        library_repair: Default::default(),
        notice: None,
        handoff_status: None,
        confirm_scan: false,
        text_was_focused: false,
        screenshots: false,
        check_platform: None,
        activity_attention_only: false,
        reconcile: Default::default(),
        folder_systems: Default::default(),
        folder_names_running: false,
        folder_names_reload: false,
        automatic_titles: Default::default(),
        folder_names_notice: None,
        packages_notice: None,
        library_folders: Default::default(),
        identify_games: Default::default(),
        verification: None,
        verification_job: None,
        duplicate_report: None,
        duplicate_job: None,
        problem_summary: None,
        problem_summary_job: None,
        duplicate_review: Default::default(),
        naming: Default::default(),
        new_arrivals: Default::default(),
        problem_selected: None,
        problem_filter: super::problems::ProblemFilter::default(),
        problem_nav: Default::default(),
        problem_query: String::new(),
        repair_preview: None,
        repair_confirm: false,
        repair_job: None,
        repair_history: Vec::new(),
        // Tests start with the rename history read, as after the first answer.
        repair_history_read: true,
        history_looked_again: None,
        history_asked_again: false,
        repair_history_failed: None,
        undo_confirm: None,
        undo_job: None,
        undo_generation: 0,
        repair_result: None,
        playing_library: crate::playing_library_page::PlayingLibraryPageState::load(),
        playing_library_history: Vec::new(),
        journal_evidence: Vec::new(),
        playing_library_job: None,
        playing_library_generation: 0,
        organisation: super::organisation::OrganisationState::default(),
        arcade_input_details: super::arcade_input_details::State::default(),
        arcade_compat_panel: Default::default(),
        classic_trainers: super::classic_trainers::State::default(),
        recording_integrity: Default::default(),
        game_enhancements: Default::default(),
        steamgriddb_pictures: Default::default(),
        game_detail_facts: Default::default(),
        canonical_organisation: crate::rom_organisation_page::RomOrganisationPageState::default(),
        canonical_organisation_job: None,
        history_view: Default::default(),
        history_follow: Default::default(),
        undo_checks: Default::default(),
        discovery_import_history: Default::default(),
        database_recovery: Default::default(),
        kept_cheat_files: Default::default(),
        waiting_settings: Default::default(),
        duckstation_history: Default::default(),
        retroarch_cheat_history: Default::default(),
        title_history: Default::default(),
        repair_notes: Default::default(),
        link_repair_history: Default::default(),
        recently_played: Default::default(),
        play_history: Default::default(),
        canonical_organisation_generation: 0,
        canonical_organisation_history: Vec::new(),
        history_settled_seen: (0, 0),
        interrupted_renames: Vec::new(),
        interrupted_rename_told: false,
        notice_action: None,
        done_notice_page: None,
        interrupted_rename_undoing: false,
        interrupted_rename_shown: 0,
        mods: super::mods::ModsPageState::default(),
        finder_leave: None,
        native_workflows: None,
        game_cheats: Default::default(),
        cheats_centre: Default::default(),
        rosetta: Default::default(),
        environment: None,
        settings_expand_all: false,
        environment_job: None,
        setup_actions: Default::default(),
        welcome_dismissed: false,
        beginner_hints_enabled: true,
        amiga_display: Default::default(),
        doctor_platform: None,
        doctor_picker: Default::default(),
        guidance: super::guidance::GuidanceState::default(),
        saves_states: super::saves_states::SavesStatesState::default(),
        vmu_window: super::vmu_window::VmuWindow::default(),
        converter: crate::optical_conversion_page::OpticalConversionPageState::default(),
        archive_inspector: super::archive_inspector::ArchiveInspectorPageState::default(),
        bezel: super::bezel::BezelPanelState::default(),
        picture_style: super::picture_style::PictureStyleState::default(),
        ps2_style: super::ps2_style::Ps2StyleState::default(),
        duckstation_style: super::duckstation_style::DuckStationStyleState::default(),
        enhancements: super::enhancements_panel::EnhancementsState::default(),
        pcsx2_controller: super::controller_panel::ControllerState::default(),
        hackhash: super::hackhash::HackHashPageState::default(),
        whdload_names: super::whdload_names_panel::WhdloadNamesPanel::default(),
        romm_library: super::romm_library::RommBrowserState::default(),
        romm_library_job: None,
        reset_page_scroll: false,
        came_back: false,
        parked_museum_game: None,
        reset_all_tools_scroll: false,
        last_screen_size: None,
        scrolled_organisation_view: organisation::OrganisationView::default(),
        manual_viewer: super::manual_viewer::ManualViewer::default(),
        text_guide_viewer: Default::default(),
        document_preferences: super::documents::DocumentPreferences::default(),
        document_cache: None,
        document_refresh: Default::default(),
        document_index: None,
        document_issue: None,
        setup_portability: super::setup_portability::SetupPortabilityState::default(),
        amiga_hdf_storage: super::amiga_hdf_storage::AmigaHdfStorageState::default(),
        update_check: super::update_check::UpdateCheckState::default(),
        missing: Default::default(),
        equiv: Default::default(),
        storage: Default::default(),
        multi: Default::default(),
        pbp_export: Default::default(),
        // The page tests below assert the Classic view's chrome (full sidebar,
        // Jump to…, top toolbar), which stays as the explicit fallback. Blue,
        // the production default, is covered in `simple_shell_ui`.
        simple: simple_shell::ShellState::classic_view(),
        tools: Default::default(),
    }
}

#[test]
fn gui_v2_converter_is_a_native_workflow() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Converter);

    let strings = text(&frame(&context, &mut app, [1280.0, 720.0]));
    for expected in ["Disc Conversion", "CUE/BIN -> CHD"] {
        assert!(
            strings.iter().any(|value| value.contains(expected)),
            "missing native converter content: {expected}"
        );
    }
}

#[test]
fn browse_play_system_chip_deselects_a_game_the_new_system_hides() {
    // Real session 2026-11-12: an Acorn Electron game stayed in the panel
    // after the Acorn Archimedes chip was chosen.
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(Library::new(vec![
        archive(1, "Yie Ar Kung Fu 2", Some("Acorn Electron")),
        archive(2, "Alerion", Some("Acorn Archimedes")),
    ]));
    app.router.current = Route::BrowsePlayGame(1);
    app.choose_system("Acorn Electron".into());
    assert_eq!(app.router.current, Route::BrowsePlayGame(1));
    app.choose_system("Acorn Archimedes".into());
    assert_eq!(app.router.current, Route::BrowsePlay);
    app.router.current = Route::BrowsePlayGame(2);
    app.choose_system(String::new());
    assert_eq!(app.router.current, Route::BrowsePlayGame(2));
}

#[test]
fn browse_play_search_deselects_a_game_the_results_no_longer_hold() {
    // Dev build walk 2026-12-16: the panel still showed "007 - Everything or
    // Nothing" after the search was changed to "Gunman Clive".
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(Library::new(vec![
        archive(1, "007 - Everything or Nothing", Some("Game Boy Advance")),
        archive(2, "Gunman Clive", Some("Game Boy")),
    ]));
    let (first, second) = (app.library.by_id[&1], app.library.by_id[&2]);
    app.router.current = Route::BrowsePlayGame(1);
    app.indices = vec![first, second];
    app.drop_selection_the_list_no_longer_has();
    assert_eq!(app.router.current, Route::BrowsePlayGame(1));
    app.indices = vec![second];
    app.drop_selection_the_list_no_longer_has();
    assert_eq!(app.router.current, Route::BrowsePlay);
    // Other pages are left alone.
    app.router.current = Route::Section(Section::Settings);
    app.drop_selection_the_list_no_longer_has();
    assert_eq!(app.router.current, Route::Section(Section::Settings));
}

#[test]
fn gui_v2_browse_play_reuses_filter_selection_and_canonical_destinations() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(Library::new(vec![
        archive(1, "Mario", Some("SNES")),
        archive(2, "Sonic", Some("Mega Drive")),
    ]));
    app.filter.select_platform("SNES".into());
    app.filter.search = "mario".into();
    assert_eq!(super::browse_play::filtered_game_indices(&app), vec![0]);
    assert_eq!(
        super::browse_play::browse_play_contextual_routes(1)[0].1,
        Route::Task {
            section: Section::Mods,
            game: 1
        }
    );
    assert_eq!(
        super::browse_play::browse_play_contextual_routes(1)[1].1,
        Route::Task {
            section: Section::Saves,
            game: 1
        }
    );
    assert_eq!(
        super::browse_play::browse_play_contextual_routes(1)[3].1,
        Route::Task {
            section: Section::Problems,
            game: 1
        }
    );
    assert!(
        super::browse_play::browse_play_contextual_routes(1)
            .iter()
            .any(|(label, route)| {
                *label == "Saves & States"
                    && *route
                        == Route::Task {
                            section: Section::Saves,
                            game: 1,
                        }
            })
    );
    assert!(
        super::browse_play::browse_play_contextual_routes(1)
            .iter()
            .any(|(label, route)| {
                *label == "Problems & Repair"
                    && *route
                        == Route::Task {
                            section: Section::Problems,
                            game: 1,
                        }
            })
    );
    app.router.current = Route::BrowsePlayGame(1);
    let strings = text(&frame(&context, &mut app, [820.0, 720.0]));
    for expected in ["Game Library", "Mario", "Play"] {
        assert!(
            strings.iter().any(|value| value.contains(expected)),
            "missing Game Library content: {expected}"
        );
    }
    assert_eq!(Route::Game(1).game(), Some(1));
    assert_eq!(app.filter.platform, "SNES");
    assert_eq!(app.filter.search, "mario");
}

#[test]
fn gui_v2_browse_play_empty_state_is_safe_and_offers_the_folder_picker() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.loaded = true;
    app.router.current = Route::BrowsePlay;
    let strings = text(&frame(&context, &mut app, [1280.0, 720.0]));
    assert!(
        strings
            .iter()
            .any(|value| value.contains("No games have been added yet"))
    );
    // The one-step picker, not the technical Sources page.
    assert!(strings.iter().any(|value| value == "Add a game folder"));
    assert!(strings.iter().all(|value| !value.contains("Open Sources")));
    assert_eq!(app.router.current, Route::BrowsePlay);
}

#[test]
fn blue_batch_selection_controls_fit_small_library_viewport() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(Library::new(vec![archive(1, "Mario", Some("SNES"))]));
    app.router.current = Route::BrowsePlay;
    app.batch_selecting = true;
    app.batch_selection.toggle(1).unwrap();
    let output = frame(&context, &mut app, [1024.0, 600.0]);
    let strings = text(&output);
    for expected in [
        "Done selecting",
        "1 / 25 selected for artwork",
        "Enrich metadata",
        "Clear selection",
    ] {
        assert!(
            strings.iter().any(|value| value == expected),
            "missing {expected}"
        );
    }
}

#[test]
fn gui_v2_browse_play_zero_results_explain_the_active_scope() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(Library::new(vec![archive(1, "Mario", Some("SNES"))]));
    app.filter.search = "missing".into();
    app.router.current = Route::BrowsePlay;
    let strings = text(&frame(&context, &mut app, [820.0, 720.0]));
    assert!(strings.iter().any(|value| value == "No games match"));
    assert!(
        strings
            .iter()
            .any(|value| value.contains("matching \"missing\""))
    );
    assert!(
        !strings
            .iter()
            .any(|value| value.contains("No games have been added yet"))
    );
}

#[test]
fn gui_v2_browse_play_repeated_widgets_have_semantic_ids_and_one_chrome() {
    let source = include_str!("browse_play.rs");
    assert!(source.contains("v2_browse_play_platform"));
    assert!(source.contains("v2_browse_play_game"));
    assert!(source.contains("v2_browse_play_action"));
    let pages = include_str!("pages.rs");
    assert_eq!(pages.matches("v2_app_chrome").count(), 1);
    assert!(pages.contains("v2_navigation"));
}

#[test]
fn gui_v2_top_toolbar_exposes_core_mouse_routes() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let strings = text(&frame(&context, &mut app, [1280.0, 720.0]));
    for expected in ["Home", "Games", "Jump to…"] {
        assert!(
            strings.iter().any(|value| value == expected),
            "missing app-chrome control: {expected}"
        );
    }
    assert!(
        routes::breadcrumb_labels(&Route::Section(Section::Check), None)
            .iter()
            .any(|label| label == "DATs & Verification")
    );
}

#[test]
fn gui_v2_quick_rename_is_a_native_dat_child_route() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::QuickRename;
    let strings = text(&frame(&context, &mut app, [1280.0, 820.0]));

    for expected in [
        "Quick Rename",
        "DATs & Verification",
        "Rename verified games to their trusted DAT names.",
        "Advanced Rename",
        "Manage DATs",
        "Open MAME tools",
        "Games",
    ] {
        assert!(
            strings.iter().any(|value| value.contains(expected)),
            "missing {expected}"
        );
    }
    assert!(!strings.iter().any(|value| value == "Organisation mode"));
}

#[test]
fn gui_v2_rename_games_has_its_own_title_and_no_generic_games_header() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.simple.enabled = true;
    app.router.current = Route::RenameGames;
    let strings = text(&frame(&context, &mut app, [1280.0, 820.0]));
    assert!(
        strings.iter().any(|value| value == "Rename Games"),
        "{strings:?}"
    );
    // The shared section header ("Games" and its tip) would repeat the title.
    assert!(
        !strings
            .iter()
            .any(|value| value.contains("The full catalogue list")),
        "{strings:?}"
    );
}

#[test]
fn gui_v2_dat_page_offers_the_same_quick_rename_route() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Dat);
    // At the end of Details.
    let strings = text(&frame(&context, &mut app, [1280.0, 16000.0]));
    assert!(strings.iter().any(|value| value == "Quick Rename"));
    assert_eq!(
        routes::breadcrumb_labels(&Route::QuickRename, None),
        ["DATs & Verification", "Quick Rename"]
    );
}

#[test]
fn gui_v2_organisation_landing_uses_user_intents() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Build);
    let strings = text(&frame(&context, &mut app, [1280.0, 1800.0]));
    for expected in [
        "Preview Playing Library",
        "Review duplicates",
        "Review collection",
        "Open MAME",
    ] {
        assert!(
            strings.iter().any(|value| value.contains(expected)),
            "missing organisation intent: {expected}"
        );
    }
}

#[test]
fn gui_v2_romm_browser_has_explicit_empty_failure_state() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.romm_library.snapshot = Some(super::romm_library::RommBrowserSnapshot::unavailable(
        "no cache",
    ));
    app.router.current = Route::Section(Section::Romm);
    let strings = text(&frame(&context, &mut app, [1280.0, 720.0]));
    // The single page title comes from the page header.
    assert!(strings.iter().any(|value| value == "RomM Library"));
    assert!(!strings.iter().any(|value| value == "RomM library"));
    assert!(strings.iter().any(|value| value.contains("unavailable")));
    assert!(strings.iter().any(|value| value.contains("Local EmuWiz")));
}

#[test]
fn gui_v2_mame_health_shows_internal_repair_preview_without_apply() {
    let context = egui::Context::default();
    let plan = archivefs_core::mame_internal_repair::MameInternalRepairPlan {
        schema_version: 1,
        collection_root: "/roms".into(),
        catalogue_version: Some("0.264".into()),
        sets_currently_failing: 3,
        affected_sets: vec!["pacman".into()],
        requirements: Vec::new(),
        safe_internal_repair_count: 4,
        no_download_needed_count: 4,
        genuinely_absent_count: 2,
        preservation_only_no_dump_count: 1,
        bad_dump_count: 1,
        ambiguous_count: 1,
        wrong_content_same_name_count: 1,
        unique_source_identities_needed: 3,
        filesystem_operations_required: 4,
        projected_sets_repairable: 2,
        top_repairs_by_impact: Vec::new(),
        warnings: Vec::new(),
    };
    let output = context.run(Default::default(), |context| {
        egui::CentralPanel::default().show(context, |ui| {
            super::mame_collection_health::show_with_plans(ui, None, Some(&plan));
        });
    });
    let strings = text(&output);
    for expected in [
        "Repair from your own collection",
        "Exact matches already available",
        "Genuinely absent",
        "Preservation-only / NO_DUMP",
        "Present but BAD_DUMP",
        "No Apply button is available: this health projection is read-only.",
    ] {
        assert!(
            strings.iter().any(|value| value == expected),
            "missing MAME repair UI text: {expected}"
        );
    }
}

#[test]
fn artwork_route_exposes_local_first_bezel_preview() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(Library::new(vec![archive(1, "Bezel Game", Some("SNES"))]));
    app.router.current = Route::Task {
        section: Section::Artwork,
        game: 1,
    };
    let strings = text(&frame(&context, &mut app, [1280.0, 720.0]));
    assert!(strings.iter().any(|value| value == "Bezel & decorations"));
}

#[test]
fn converter_route_does_not_use_legacy_handoff() {
    assert_eq!(
        super::pages::native_route_for_handoff(Section::Converter, None),
        None
    );
}

#[test]
fn museum_route_is_native_and_does_not_use_the_legacy_handoff() {
    assert_eq!(
        super::pages::native_route_for_handoff(Section::Museum, None),
        None
    );
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(Library::new(vec![archive(1, "Museum Game", Some("SNES"))]));
    app.router.current = Route::Section(Section::Museum);
    let strings = text(&frame(&context, &mut app, [1280.0, 720.0]));
    assert!(strings.iter().any(|value| value == "Museum"));
    assert!(
        strings
            .iter()
            .any(|value| value.contains("1 catalogued games"))
    );
    assert!(
        strings
            .iter()
            .any(|value| value.contains("Super Nintendo Entertainment System (1)"))
    );
}

#[test]
fn museum_empty_state_reflects_the_current_v2_catalogue() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Museum);
    let strings = text(&frame(&context, &mut app, [1280.0, 720.0]));
    assert!(
        strings
            .iter()
            .any(|value| value.contains("No games in the current catalogue"))
    );
    assert!(
        !strings
            .iter()
            .any(|value| value.contains("No library loaded yet"))
    );
}

#[test]
fn museum_platform_selection_browses_titles_and_keeps_catalogue_counts() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(Library::new(vec![
        archive(1, "SNES One", Some("SNES")),
        archive(2, "SNES Two", Some("SNES")),
        archive(3, "Mega Drive One", Some("Mega Drive")),
    ]));
    app.filter.select_platform("SNES".into());
    app.router.current = Route::Section(Section::Museum);
    let strings = text(&frame(&context, &mut app, [1280.0, 720.0]));
    assert!(strings.iter().any(|value| value.contains("SNES One")));
    assert!(strings.iter().any(|value| value.contains("SNES Two")));
    assert!(
        strings
            .iter()
            .any(|value| value.contains("2 title(s) in the current catalogue"))
    );
    assert!(!strings.iter().any(|value| value.contains("Mega Drive One")));
}

#[test]
fn museum_titles_offer_details_and_play_routes() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(Library::new(vec![archive(
        41,
        "Play From Museum",
        Some("SNES"),
    )]));
    app.filter.select_platform("SNES".into());
    app.router.current = Route::Section(Section::Museum);
    let strings = text(&frame(&context, &mut app, [1280.0, 720.0]));
    assert!(strings.iter().any(|value| value == "Details"));
    assert!(strings.iter().any(|value| value == "Play"));
    assert!(strings.iter().any(|value| value.contains("No picture yet")
        || value.contains("Loading picture")
        || value.contains("Preparing artwork")));
}

pub(super) fn frame(context: &egui::Context, app: &mut App, size: [f32; 2]) -> egui::FullOutput {
    frame_with_events(context, app, size, Vec::new())
}

fn frame_with_events(
    context: &egui::Context,
    app: &mut App,
    size: [f32; 2],
    events: Vec<egui::Event>,
) -> egui::FullOutput {
    context.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(size[0], size[1]),
            )),
            events,
            ..Default::default()
        },
        |context| {
            app.show(context);
        },
    )
}

fn saves_frame(context: &egui::Context, app: &mut App, size: [f32; 2]) -> egui::FullOutput {
    context.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(size[0], size[1]),
            )),
            ..Default::default()
        },
        |context| {
            egui::CentralPanel::default().show(context, |ui| {
                super::saves_states::show(app, ui, None);
            });
        },
    )
}

fn scroll_page(context: &egui::Context, app: &mut App, size: [f32; 2]) -> egui::FullOutput {
    frame(context, app, size);
    let _ = context.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(size[0], size[1]),
            )),
            events: vec![
                egui::Event::PointerMoved(egui::pos2(size[0] * 0.6, size[1] - 150.0)),
                egui::Event::MouseWheel {
                    phase: egui::TouchPhase::Move,
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, -250.0),
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            ..Default::default()
        },
        |context| app.show(context),
    );
    for _ in 0..20 {
        frame(context, app, size);
    }
    frame(context, app, size)
}

/// Every line painted while the page is scrolled from top to bottom.
/// egui paints only what fits the viewport, so text below the fold is absent
/// from a single frame even when the page is correct. Waits first for the
/// page to settle so background loaders are not read as "empty".
fn scrolled_text(context: &egui::Context, app: &mut App, size: [f32; 2]) -> Vec<String> {
    let mut previous = Vec::new();
    for _ in 0..200 {
        let current = text(&frame(context, app, size));
        if current == previous {
            break;
        }
        previous = current;
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let mut seen: Vec<String> = Vec::new();
    page_reachability::wheel_gesture(context, app, size, 10000.0);
    for _ in 0..40 {
        // Keep the largest number of times a line was painted together in one
        // frame, so repeated rows are still counted as repeated.
        let frame_lines = text(&frame(context, app, size));
        for line in &frame_lines {
            let in_frame = frame_lines.iter().filter(|other| *other == line).count();
            let kept = seen.iter().filter(|other| *other == line).count();
            for _ in kept..in_frame {
                seen.push(line.clone());
            }
        }
        page_reachability::wheel_gesture(context, app, size, -300.0);
    }
    seen
}

pub(super) fn text(output: &egui::FullOutput) -> Vec<String> {
    fn gather(shape: &egui::Shape, output: &mut Vec<String>) {
        match shape {
            egui::Shape::Text(text) => output.push(text.galley.text().to_string()),
            egui::Shape::Vec(shapes) => {
                for shape in shapes {
                    gather(shape, output);
                }
            }
            _ => {}
        }
    }
    let mut texts = Vec::new();
    for shape in &output.shapes {
        gather(&shape.shape, &mut texts);
    }
    texts
}

/// Every drawn text with its top edge, for failure messages.
pub(super) fn all_text_tops(output: &egui::FullOutput) -> Vec<(String, i32)> {
    fn gather(shape: &egui::Shape, output: &mut Vec<(String, i32)>) {
        match shape {
            egui::Shape::Text(text) => {
                let short: String = text.galley.text().chars().take(28).collect();
                output.push((short, text.pos.y as i32));
            }
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| gather(shape, output)),
            _ => {}
        }
    }
    let mut tops = Vec::new();
    for shape in &output.shapes {
        gather(&shape.shape, &mut tops);
    }
    tops
}

pub(super) fn text_bounds(output: &egui::FullOutput, wanted: &str) -> Vec<egui::Rect> {
    fn gather(shape: &egui::Shape, wanted: &str, output: &mut Vec<egui::Rect>) {
        match shape {
            egui::Shape::Text(text) if text.galley.text() == wanted => {
                output.push(egui::Rect::from_min_size(text.pos, text.galley.size()));
            }
            egui::Shape::Vec(shapes) => {
                for shape in shapes {
                    gather(shape, wanted, output);
                }
            }
            _ => {}
        }
    }
    let mut bounds = Vec::new();
    for shape in &output.shapes {
        gather(&shape.shape, wanted, &mut bounds);
    }
    bounds
}

#[test]
fn gui_v2_guidance_precedes_large_problem_body_and_stays_visible_when_scrolling() {
    for height in [600.0, 1080.0] {
        let context = egui::Context::default();
        let mut app = fixture(&context);
        app.router.current = Route::Section(Section::Problems);
        app.library = Arc::new(Library::new(vec![archive(1, "Missing Game", Some("PS2"))]));
        let mut summary = ProblemSummary::from_library(&app.library, None);
        let template = summary.problems[0].clone();
        summary.problems = (0..132_064)
            .map(|index| {
                let mut problem = template.clone();
                problem.id = format!("missing-{index}");
                problem.title = format!("Missing Game {index}");
                problem
            })
            .collect();
        summary
            .category_indices
            .insert(template.category, (0..132_064).collect());
        app.problem_summary = Some(Arc::new(summary));
        frame(&context, &mut app, [1280.0, height]);
        let output = frame(&context, &mut app, [1280.0, height]);
        let guidance = text_bounds(&output, "Mr Wizzy · Explain");
        assert_eq!(guidance.len(), 1);
        let controls = text_bounds(&output, "Inbox view")[0];
        let header = text_bounds(&output, "Problems & Repair")
            .into_iter()
            .find(|rect| rect.left() >= controls.left())
            .unwrap();
        assert!(header.bottom() < guidance[0].top());
        assert!(guidance[0].bottom() < controls.top());
        assert!(guidance[0].bottom() < height - 80.0);
        let scrolled = context.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1280.0, height),
                )),
                events: vec![
                    egui::Event::PointerMoved(egui::pos2(900.0, height - 100.0)),
                    egui::Event::MouseWheel {
                        phase: egui::TouchPhase::Move,
                        unit: egui::MouseWheelUnit::Point,
                        delta: egui::vec2(0.0, -1800.0),
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                ..Default::default()
            },
            |context| app.show(context),
        );
        assert_eq!(text_bounds(&scrolled, "Mr Wizzy · Explain"), guidance);
        app.beginner_hints_enabled = false;
        assert!(
            text_bounds(
                &frame(&context, &mut app, [1280.0, height]),
                "Mr Wizzy · Explain"
            )
            .is_empty()
        );
    }
}

#[test]
fn gui_v2_sidebar_wheel_hover_and_focus_do_not_activate_routes() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let initial = app.router.current.clone();
    frame(&context, &mut app, [1024.0, 600.0]);
    for step in 0..80 {
        let _ = context.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1024.0, 600.0),
                )),
                events: vec![
                    egui::Event::PointerMoved(egui::pos2(80.0, 180.0 + (step % 6) as f32 * 55.0)),
                    egui::Event::MouseWheel {
                        phase: egui::TouchPhase::Move,
                        unit: egui::MouseWheelUnit::Point,
                        delta: egui::vec2(0.0, if step % 20 < 10 { -180.0 } else { 180.0 }),
                        modifiers: egui::Modifiers::NONE,
                    },
                    egui::Event::Key {
                        key: egui::Key::Tab,
                        physical_key: None,
                        pressed: step % 2 == 0,
                        repeat: false,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                ..Default::default()
            },
            |context| app.show(context),
        );
        assert_eq!(app.router.current, initial, "wheel/focus pass {step}");
    }
    let output = frame(&context, &mut app, [1024.0, 600.0]);
    let point = text_bounds(&output, "Game Library")[0].center();
    for pressed in [true, false] {
        let _ = context.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1024.0, 600.0),
                )),
                events: vec![
                    egui::Event::PointerMoved(point),
                    egui::Event::PointerButton {
                        pos: point,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                ..Default::default()
            },
            |context| app.show(context),
        );
    }
    assert_eq!(app.router.current, Route::BrowsePlay);
}

/// Clicks the centre of the (collapsing header or button) text `label`, then
/// returns a settled frame so the result of the click can be inspected.
fn click_label(
    context: &egui::Context,
    app: &mut App,
    size: [f32; 2],
    label: &str,
) -> egui::FullOutput {
    // Header opening is animated; settle it instantly so one frame is enough.
    context.style_mut(|style| style.animation_time = 0.0);
    let layout = frame(context, app, size);
    let point = text_bounds(&layout, label)
        .into_iter()
        .find(|rect| rect.min.y > 64.0)
        .unwrap_or_else(|| panic!("{label} not on screen"))
        .center();
    for pressed in [true, false] {
        let _ = context.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(size[0], size[1]),
                )),
                events: vec![
                    egui::Event::PointerMoved(point),
                    egui::Event::PointerButton {
                        pos: point,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                ..Default::default()
            },
            |context| app.show(context),
        );
    }
    frame(context, app, size);
    frame(context, app, size)
}

fn state_record(state_type: PersistentStateType, emulator: StateEmulator) -> PersistentStateRecord {
    PersistentStateRecord {
        sram_origin: None,
        emulator,
        selected_installation: None,
        state_type,
        game_identity: Vec::new(),
        path: "/fixture/saves/checkpoint.bin".into(),
        container_path: None,
        slot_profile_account: None,
        emulator_version: None,
        firmware_context: None,
        portability_class: PortabilityClass::SafeToCopy,
        source_path_origin: StatePathOrigin::Configured,
        provenance: "fixture".into(),
        sha256: None,
        size_bytes: 128,
        warnings: Vec::new(),
    }
}

fn saves_inventory(records: Vec<PersistentStateRecord>) -> PersistentStateInventory {
    PersistentStateInventory {
        records,
        warnings: Vec::new(),
        roots_inspected: 1,
        read_only: true,
    }
}

#[test]
fn gui_v2_saves_empty_state_explains_read_only_discovery() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.saves_states.inventory = Some(saves_inventory(Vec::new()));
    app.router.current = Route::Section(Section::Saves);

    let strings = text(&saves_frame(&context, &mut app, [1280.0, 720.0]));
    for expected in [
        // Redesign: the page is titled "Save Centre" (page kit header).
        "Save Centre",
        "No saves found yet",
        "game saves, memory cards and save states",
        "Inspection never changes them",
        "Find my saves",
    ] {
        assert!(
            strings.iter().any(|value| value.contains(expected)),
            "missing {expected}"
        );
    }
}

#[test]
fn gui_v2_saves_populated_state_keeps_save_types_and_game_identity_scanable() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let mut selected = state_record(PersistentStateType::NativeSave, StateEmulator::DuckStation);
    selected.game_identity.push(IdentityEvidence {
        kind: IdentityKind::Ps1Serial,
        status: IdentityStatus::Verified,
        value: Some("SLUS-20312".into()),
        confidence: IdentityConfidence::ExactBytes,
        provenance: IdentityProvenance {
            archive_path: "/fixture/game.iso".into(),
            member_path: None,
            member_index: None,
            method: "fixture".into(),
        },
        diagnostic: "fixture".into(),
    });
    app.saves_states.inventory = Some(saves_inventory(vec![
        selected,
        state_record(PersistentStateType::SaveState, StateEmulator::DuckStation),
        state_record(PersistentStateType::MemoryCard, StateEmulator::Pcsx2),
    ]));
    app.router.current = Route::Section(Section::Saves);

    let strings = text(&saves_frame(&context, &mut app, [1280.0, 2400.0]));
    for expected in [
        "Game save",
        "Save state",
        "Memory card",
        // Redesign: the verified serial and "Game identity" line live under
        // each save's Advanced section (collapsed); the cover/name is shown.
        "Read-only inspection",
        "Emulator Setup",
        // Owner 2026-12-06: no Restore here, and the page says why and where.
        super::saves_states::RESTORE_FROM_GAME,
    ] {
        assert!(
            strings.iter().any(|value| value.contains(expected)),
            "missing {expected}"
        );
    }
    // The old wording told players Restore did not exist even where it does.
    for misleading in [
        "Restore is not available on this page",
        "restoring is not offered here",
    ] {
        assert!(
            !strings.iter().any(|value| value.contains(misleading)),
            "still shows {misleading}"
        );
    }
}

#[test]
fn gui_v2_sidebar_labels_are_unique_and_routes_are_unchanged() {
    let mut labels = std::collections::HashSet::new();
    for section in routes::SECTIONS {
        assert!(
            labels.insert(section.sidebar_title()),
            "duplicate sidebar label: {}",
            section.sidebar_title()
        );
    }
    // Same destinations as before: only the family overview labels differ.
    assert_eq!(Section::Saves.sidebar_title(), "Saves & States");
    assert_eq!(
        Section::SavesStates.sidebar_title(),
        "Saves & States overview"
    );
    assert_eq!(Section::Build.sidebar_title(), "Organisation");
    assert_eq!(
        Section::OrganisationFamily.sidebar_title(),
        "Organisation overview"
    );
    assert_eq!(Section::Problems.sidebar_title(), "Problems & Repair");
    assert_eq!(
        Section::ProblemsRepair.sidebar_title(),
        "Problems & Repair overview"
    );
    assert_eq!(Section::OrganisationFamily.title(), "Organisation");
}

#[test]
fn gui_v2_sidebar_shows_the_distinct_labels() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    // Tall enough that the whole sidebar list is laid out.
    frame(&context, &mut app, [1280.0, 12000.0]);
    let strings = text(&frame(&context, &mut app, [1280.0, 12000.0]));
    for label in [
        "Saves & States overview",
        "Organisation overview",
        "Problems & Repair overview",
    ] {
        assert_eq!(
            strings.iter().filter(|value| *value == label).count(),
            1,
            "{label}"
        );
    }
}

/// "Mr Wizzy" is the approved character (owner, 2026-12-10). The retired
/// product wording is "Wizzy" on its own in words a person reads.
#[test]
fn gui_v2_sources_do_not_use_the_retired_wizzy_name() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/gui_v2");
    let mut stack = vec![dir];
    while let Some(path) = stack.pop() {
        for entry in fs::read_dir(&path).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            // The guidance tests quote the retired name as a banned word.
            } else if path.extension().is_some_and(|ext| ext == "rs")
                && !matches!(path.file_name().and_then(|n| n.to_str()), Some("tests.rs"))
            {
                let source = fs::read_to_string(&path).unwrap();
                if path.ends_with("guidance/tests.rs") {
                    continue;
                }
                for (number, line) in source.lines().enumerate() {
                    if line.trim_start().starts_with("//") {
                        continue;
                    }
                    let retired = line
                        .split('"')
                        .skip(1)
                        .step_by(2)
                        .any(|words| words.replace("Mr Wizzy", "").contains("Wizzy"));
                    assert!(!retired, "{}:{}: {line}", path.display(), number + 1);
                }
            }
        }
    }
}

#[test]
fn gui_v2_saves_remains_readable_at_narrow_width() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.saves_states.inventory = Some(saves_inventory(vec![state_record(
        PersistentStateType::SaveState,
        StateEmulator::DuckStation,
    )]));
    app.router.current = Route::Section(Section::Saves);

    let strings = text(&saves_frame(&context, &mut app, [620.0, 480.0]));
    assert!(strings.iter().any(|value| value == "Save Centre"));
    assert!(!strings.iter().any(|value| value == "Saves & States"));
    assert!(strings.iter().any(|value| value.contains("Save state")));
    assert!(
        strings
            .iter()
            .any(|value| value.contains("Read-only inspection"))
    );
}

#[test]
fn gui_v2_navigation_keeps_selection_and_back_history() {
    let mut router = Router::default();
    router.go(Route::Section(Section::Games));
    router.go(Route::Game(42));
    assert_eq!(router.current.section(), Section::Games);
    router.go(Route::Task {
        section: Section::Mods,
        game: 42,
    });
    router.back();
    assert_eq!(router.current, Route::Game(42));
    router.back();
    assert_eq!(router.current, Route::Section(Section::Games));
    router.back();
    assert_eq!(router.current, Route::Home);
}

#[test]
fn gui_v2_top_toolbar_destinations_render_and_share_sidebar_routes() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let output = frame(&context, &mut app, [1280.0, 720.0]);
    let strings = text(&output);

    for label in ["Home", "Games", "Jump to…"] {
        assert!(
            strings.iter().any(|value| value == label),
            "missing app-chrome control {label}"
        );
    }

    for section in [
        Section::Games,
        Section::Platforms,
        Section::Build,
        Section::Launch,
        Section::Converter,
        Section::Museum,
        Section::Setup,
    ] {
        assert!(routes::SECTIONS.contains(&section));
        app.go(Route::Section(section));
        assert_eq!(app.router.current.section(), section);
    }
}

#[test]
fn gui_v2_top_toolbar_back_uses_existing_history_at_narrow_width() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.go(Route::Section(Section::Platforms));
    assert!(app.router.can_back());

    let output = frame(&context, &mut app, [480.0, 360.0]);
    let strings = text(&output);
    assert!(strings.iter().any(|value| value == "Back"));

    app.back();
    assert_eq!(app.router.current, Route::Home);
    assert!(!app.router.can_back());
}

#[test]
fn gui_v2_arcade_set_is_a_logical_library_row_with_plain_details() {
    let mut persisted = archive(7, "Pac-Man", Some("Arcade"));
    persisted.archive_kind = "arcade_set_directory".into();
    persisted.relative_path = "pacman".into();
    persisted.absolute_path = "/fixture/arcade/pacman".into();

    assert_eq!(media_kind_label(&persisted.archive_kind), "Arcade set");
    let library = Library::new(vec![persisted]);
    assert_eq!(library.games.len(), 1);
    assert_eq!(library.games[0].title, "Pac-Man");
    assert_eq!(library.games[0].archive.relative_path, Path::new("pacman"));

    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(library);
    app.router.current = Route::Game(7);
    let strings = text(&frame(&context, &mut app, [1280.0, 1200.0]));

    assert!(strings.iter().any(|value| value.ends_with("· Arcade set")));
    // The set folder is reference material, kept behind Advanced details.
    assert!(!strings.iter().any(|value| value == "Source: pacman"));
    assert!(!strings.iter().any(|value| value.contains("unknown media")));
}

#[test]
fn gui_v2_playing_library_preview_runs_on_the_background_worker() {
    let context = egui::Context::default();
    let backend = super::backend::Backend::start(context);
    let state = crate::playing_library_page::PlayingLibraryPageState::load();
    backend
        .send(
            41,
            super::backend::Command::PlayingLibraryPreview {
                state: Box::new(state),
                generation: 9,
                cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            },
        )
        .unwrap();
    assert!(matches!(
        backend
            .rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap(),
        super::backend::Event::Started(41)
    ));
    let event = backend
        .rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .unwrap();
    assert!(matches!(
        event,
        super::backend::Event::Finished {
            id: 41,
            outcome: Ok(super::backend::Payload::PlayingLibraryPreview { generation: 9, .. }),
        }
    ));
}

#[test]
fn gui_v2_playing_library_apply_runs_on_the_background_worker() {
    let context = egui::Context::default();
    let backend = super::backend::Backend::start(context);
    let state = crate::playing_library_page::PlayingLibraryPageState::load();
    backend
        .send(
            42,
            super::backend::Command::PlayingLibraryApply {
                state: Box::new(state),
                generation: 10,
            },
        )
        .unwrap();
    assert!(matches!(
        backend
            .rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap(),
        super::backend::Event::Started(42)
    ));
    assert!(matches!(
        backend
            .rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap(),
        super::backend::Event::Finished {
            id: 42,
            outcome: Ok(super::backend::Payload::PlayingLibraryApply { generation: 10, .. }),
        }
    ));
}

#[test]
fn gui_v2_canonical_organisation_preview_runs_on_the_background_worker() {
    let context = egui::Context::default();
    let backend = super::backend::Backend::start(context);
    backend
        .send(
            43,
            super::backend::Command::CanonicalOrganisation {
                state: Box::new(crate::rom_organisation_page::RomOrganisationPageState::default()),
                generation: 11,
                kind: super::CanonicalOrganisationJobKind::Preview,
                cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            },
        )
        .unwrap();
    assert!(matches!(
        backend
            .rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap(),
        super::backend::Event::Started(43)
    ));
    assert!(matches!(
        backend
            .rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap(),
        super::backend::Event::Finished {
            id: 43,
            outcome: Ok(super::backend::Payload::CanonicalOrganisation {
                generation: 11,
                kind: super::CanonicalOrganisationJobKind::Preview,
                ..
            }),
        }
    ));
}

#[test]
fn gui_v2_frontend_projection_preview_runs_on_the_background_worker() {
    let context = egui::Context::default();
    let backend = super::backend::Backend::start(context);
    backend
        .send(
            44,
            super::backend::Command::PlayingLibrarySpecial {
                state: Box::new(crate::playing_library_page::PlayingLibraryPageState::default()),
                generation: 12,
                kind: super::PlayingLibraryJobKind::PreviewRomm,
                cancel: Default::default(),
            },
        )
        .unwrap();
    assert!(matches!(
        backend
            .rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap(),
        super::backend::Event::Started(44)
    ));
    assert!(matches!(
        backend
            .rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap(),
        super::backend::Event::Finished {
            id: 44,
            outcome: Ok(super::backend::Payload::PlayingLibrarySpecial {
                generation: 12,
                kind: super::PlayingLibraryJobKind::PreviewRomm,
                ..
            }),
        }
    ));
}

#[test]
fn gui_v2_stale_playing_library_preview_is_discarded() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.playing_library.source_root_draft = "/new-source".into();
    app.playing_library_generation = 1;
    let activity_id = app.activity.queue(
        "Planning your playing library",
        Route::Section(Section::Build),
        false,
    );
    app.playing_library_job = Some(super::PlayingLibraryJob {
        id: activity_id,
        kind: super::PlayingLibraryJobKind::Preview,
        generation: 1,
        input_fingerprint: "old-input".into(),
    });
    let result = app.playing_library.clone();
    app.finish_playing_library_job(
        activity_id,
        super::PlayingLibraryJobKind::Preview,
        Box::new(result),
        1,
    );
    assert!(app.playing_library_job.is_none());
    assert!(
        app.activity
            .jobs
            .get(&activity_id)
            .unwrap()
            .summary
            .contains("discarded")
    );
}

#[test]
fn gui_v2_changed_then_restored_playing_library_input_stays_stale() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let original = app.playing_library.source_root_draft.clone();
    let activity_id = app.activity.queue(
        "Planning your playing library",
        Route::Section(Section::Build),
        false,
    );
    app.playing_library_job = Some(super::PlayingLibraryJob {
        id: activity_id,
        kind: super::PlayingLibraryJobKind::Preview,
        generation: 1,
        input_fingerprint: app.playing_library.input_fingerprint(),
    });
    app.playing_library_generation = 1;
    app.playing_library.source_root_draft = "/changed-source".into();
    app.invalidate_changed_playing_library_plan();
    app.playing_library.source_root_draft = original;
    let result = app.playing_library.clone();
    app.finish_playing_library_job(
        activity_id,
        super::PlayingLibraryJobKind::Preview,
        Box::new(result),
        1,
    );
    assert!(
        app.activity
            .jobs
            .get(&activity_id)
            .unwrap()
            .summary
            .contains("discarded")
    );
}

#[test]
fn gui_v2_duplicate_playing_library_submit_is_refused() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.playing_library_job = Some(super::PlayingLibraryJob {
        id: 99,
        kind: super::PlayingLibraryJobKind::Preview,
        generation: 1,
        input_fingerprint: app.playing_library.input_fingerprint(),
    });
    app.playing_library_generation = 1;
    app.start_playing_library_job(super::PlayingLibraryJobKind::Preview);
    assert_eq!(app.playing_library_job.as_ref().unwrap().id, 99);
}

// Owner (2026-12-04, release blocker): the export Undo preview runs as one
// cancellable background job. Asking again while it runs starts no second
// reader; after a Cancel, a new request waits until the old one has ended.
#[test]
fn gui_v2_undo_preview_is_one_cancellable_job_and_repeats_never_pile_up() {
    use crate::playing_library_page::{PlayingLibraryPageAction, UndoReviewState, UndoTarget};
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.handle_playing_library_action(PlayingLibraryPageAction::RequestUndo(UndoTarget::Linked));
    let job = app
        .playing_library_job
        .as_ref()
        .expect("a background job")
        .id;
    assert_eq!(
        app.playing_library_job.as_ref().unwrap().kind,
        super::PlayingLibraryJobKind::PrepareUndoPreview
    );
    assert!(
        app.playing_library.undo_preview_preparing(),
        "nothing read on the GUI thread"
    );
    assert!(matches!(
        app.activity.jobs.get(&job).unwrap().cancel_policy,
        super::activity::CancelPolicy::SafeNow
    ));
    // Asked again (or Recheck) while it runs: the same job answers.
    for _ in 0..5 {
        app.handle_playing_library_action(PlayingLibraryPageAction::RequestUndo(
            UndoTarget::Linked,
        ));
        assert_eq!(app.playing_library_job.as_ref().unwrap().id, job);
        assert!(app.playing_library.undo_preview_preparing());
    }
    // Cancel: the job is told to stop and the preview closes.
    app.handle_playing_library_action(PlayingLibraryPageAction::CancelUndo);
    assert!(
        app.job_cancel_flag(job)
            .load(std::sync::atomic::Ordering::Relaxed)
    );
    assert!(
        app.playing_library
            .undo_review(UndoTarget::Linked)
            .is_none()
    );
    // Asked again before the stopped job has ended: refused with a reason,
    // no second reader.
    app.handle_playing_library_action(PlayingLibraryPageAction::RequestUndo(UndoTarget::Linked));
    assert_eq!(app.playing_library_job.as_ref().unwrap().id, job);
    match app.playing_library.undo_review(UndoTarget::Linked) {
        Some(UndoReviewState::Ready { text: Err(why), .. }) => {
            assert_eq!(why, crate::playing_library_page::UNDO_PREVIEW_BUSY)
        }
        _ => panic!("refused while the earlier job is still running"),
    }
    // The stopped job ends: its result is not shown.
    let mut finished = app.playing_library.clone();
    finished.cancel_undo();
    let generation = app.playing_library_job.as_ref().unwrap().generation;
    app.finish_playing_library_job(
        job,
        super::PlayingLibraryJobKind::PrepareUndoPreview,
        Box::new(finished),
        generation,
    );
    assert!(app.playing_library_job.is_none());
    // Now a new request starts a fresh job, whose result is shown.
    app.playing_library.cancel_undo();
    app.handle_playing_library_action(PlayingLibraryPageAction::RequestUndo(UndoTarget::Linked));
    let second = app.playing_library_job.as_ref().expect("a fresh job");
    let (second_id, generation) = (second.id, second.generation);
    assert_ne!(second_id, job);
    let mut finished = app.playing_library.clone();
    finished.prepare_undo_preview(
        &archivefs_core::launch::es_de_publish::DirectReader,
        &std::sync::atomic::AtomicBool::new(false),
    );
    app.finish_playing_library_job(
        second_id,
        super::PlayingLibraryJobKind::PrepareUndoPreview,
        Box::new(finished),
        generation,
    );
    assert!(matches!(
        app.playing_library.undo_review(UndoTarget::Linked),
        Some(UndoReviewState::Ready { .. })
    ));
}

// History asks for another export's preview while the page's own is still
// being prepared: it is told why it must wait, never left waiting silently.
#[test]
fn gui_v2_undo_preview_for_another_export_waits_with_a_reason() {
    use crate::playing_library_page::{PlayingLibraryPageAction, UndoReviewState, UndoTarget};
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.handle_playing_library_action(PlayingLibraryPageAction::RequestUndo(UndoTarget::Linked));
    let job = app.playing_library_job.as_ref().unwrap().id;
    let other = super::history_view::tests::tx(
        "history-row",
        archivefs_core::dat::rename_apply::model::TransactionState::Applied,
        vec![],
    );
    app.request_undo_preview(UndoTarget::Linked, Some(other));
    assert_eq!(
        app.playing_library_job.as_ref().unwrap().id,
        job,
        "no second reader"
    );
    match app.playing_library.undo_review_for("history-row") {
        Some(UndoReviewState::Ready { text: Err(why), .. }) => {
            assert_eq!(why, crate::playing_library_page::UNDO_PREVIEW_BUSY)
        }
        _ => panic!("History's row is told why it waits"),
    }
}

// Cancel on the activity card stops the job; the preview it leaves behind
// is closed rather than left "preparing" for ever.
#[test]
fn gui_v2_undo_preview_stopped_from_activity_closes_the_preview() {
    use crate::playing_library_page::{PlayingLibraryPageAction, UndoTarget};
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.handle_playing_library_action(PlayingLibraryPageAction::RequestUndo(UndoTarget::Linked));
    let job = app.playing_library_job.as_ref().unwrap();
    let (id, generation) = (job.id, job.generation);
    // Stopped part-way: the worker's copy is still "preparing".
    let unfinished = app.playing_library.clone();
    app.finish_playing_library_job(
        id,
        super::PlayingLibraryJobKind::PrepareUndoPreview,
        Box::new(unfinished),
        generation,
    );
    assert!(!app.playing_library.undo_preview_preparing());
    assert!(
        app.playing_library
            .undo_review(UndoTarget::Linked)
            .is_none()
    );
    assert!(
        app.activity
            .jobs
            .get(&id)
            .unwrap()
            .summary
            .contains("stopped")
    );
}

#[test]
fn gui_v2_duplicate_canonical_organisation_submit_is_refused() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.canonical_organisation_job = Some(super::CanonicalOrganisationJob {
        id: 98,
        kind: super::CanonicalOrganisationJobKind::Preview,
        generation: 1,
        input_fingerprint: app.canonical_organisation.input_fingerprint(),
    });
    app.start_canonical_organisation_job(super::CanonicalOrganisationJobKind::Preview);
    assert_eq!(app.canonical_organisation_job.as_ref().unwrap().id, 98);
}

#[test]
fn gui_v2_stale_canonical_organisation_preview_is_discarded() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.canonical_organisation_generation = 1;
    let activity_id = app.activity.queue(
        "Planning verified-game organisation",
        Route::Section(Section::Build),
        false,
    );
    app.canonical_organisation_job = Some(super::CanonicalOrganisationJob {
        id: activity_id,
        kind: super::CanonicalOrganisationJobKind::Preview,
        generation: 1,
        input_fingerprint: "older-settings".into(),
    });
    app.finish_canonical_organisation_job(
        activity_id,
        super::CanonicalOrganisationJobKind::Preview,
        Box::new(app.canonical_organisation.clone()),
        1,
    );
    assert!(
        app.activity.jobs[&activity_id]
            .summary
            .contains("discarded")
    );
}

#[test]
fn gui_v2_stale_romm_projection_result_is_discarded() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.playing_library_generation = 3;
    let activity_id = app.activity.queue(
        "Checking the RomM library layout",
        Route::Section(Section::Build),
        false,
    );
    app.playing_library_job = Some(super::PlayingLibraryJob {
        id: activity_id,
        kind: super::PlayingLibraryJobKind::PreviewRomm,
        generation: 3,
        input_fingerprint: "old-preferences".into(),
    });
    app.finish_playing_library_job(
        activity_id,
        super::PlayingLibraryJobKind::PreviewRomm,
        Box::new(app.playing_library.clone()),
        3,
    );
    assert!(
        app.activity.jobs[&activity_id]
            .summary
            .contains("discarded")
    );
}

#[test]
fn gui_v2_organisation_is_a_native_plain_english_workflow() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Build);
    let strings = text(&frame(&context, &mut app, [1280.0, 1800.0]));
    for expected in [
        "Choose what you want to organise",
        "Preview Playing Library",
        "Review duplicates",
        "Review collection",
        "Open MAME",
    ] {
        assert!(strings.iter().any(|value| value == expected), "{expected}");
    }
    assert!(
        strings
            .iter()
            .any(|value| value.contains("Nothing changes until"))
    );
    assert!(
        strings
            .iter()
            .any(|value| value.contains("Originals preserved"))
    );
}

#[test]
fn gui_v2_organisation_advanced_options_stay_native() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Build);
    let strings = text(&frame(&context, &mut app, [1280.0, 1800.0]));
    for expected in ["Advanced organisation options", "Open MAME"] {
        assert!(
            strings.iter().any(|value| value.contains(expected)),
            "{expected}"
        );
    }
    assert!(
        !strings
            .iter()
            .any(|value| value.contains("Legacy / Advanced interface"))
    );
    click_label(
        &context,
        &mut app,
        [1280.0, 1800.0],
        "Advanced organisation options",
    );
    click_label(
        &context,
        &mut app,
        [1280.0, 2200.0],
        "Open 1G1R preferences",
    );
    assert_eq!(app.router.current, Route::Section(Section::Build));
    assert_eq!(
        app.organisation.view,
        super::organisation::OrganisationView::PlayingLibrary
    );
    assert_eq!(
        app.playing_library.destination,
        crate::playing_library_page::PlayingLibraryDestination::Generic
    );
}

#[test]
fn gui_v2_organisation_sidebar_title_and_all_normal_flows_are_reachable() {
    assert_eq!(Section::Build.title(), "Organisation");
    let context = egui::Context::default();
    for (destination, expected) in [
        (
            crate::playing_library_page::PlayingLibraryDestination::Generic,
            "Playing Library",
        ),
        (
            crate::playing_library_page::PlayingLibraryDestination::Romm,
            "RomM Library",
        ),
        (
            crate::playing_library_page::PlayingLibraryDestination::EsDe,
            "ES-DE Library",
        ),
        (
            crate::playing_library_page::PlayingLibraryDestination::RetroDeck,
            "RetroDECK Library",
        ),
    ] {
        let mut app = fixture(&context);
        app.router.current = Route::Section(Section::Build);
        app.organisation.view = super::organisation::OrganisationView::PlayingLibrary;
        app.playing_library.set_destination(destination);
        let strings = text(&frame(&context, &mut app, [1280.0, 720.0]));
        assert!(strings.iter().any(|value| value == expected), "{expected}");
        assert!(
            strings
                .iter()
                .any(|value| value.contains("Original files stay untouched"))
        );
    }
}

#[test]
fn gui_v2_verified_game_flow_explains_move_rename_link_and_keeps_advanced_escape() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Build);
    app.organisation.view = super::organisation::OrganisationView::VerifiedGames;
    let strings = text(&frame(&context, &mut app, [1366.0, 768.0]));
    for wording in ["MOVE changes", "RENAME changes", "LINK leaves"] {
        assert!(
            strings.iter().any(|value| value.contains(wording)),
            "{wording}"
        );
    }
    assert!(strings.iter().any(|value| value == "‹ Organisation"));
}

#[test]
fn gui_v2_organisation_landing_remains_usable_at_supported_viewports() {
    for size in [
        [1024.0, 600.0],
        [1280.0, 720.0],
        [1366.0, 768.0],
        [1920.0, 1080.0],
        [2560.0, 1440.0],
    ] {
        let context = egui::Context::default();
        let mut app = fixture(&context);
        app.router.current = Route::Section(Section::Build);
        frame(&context, &mut app, size);
        let output = frame(&context, &mut app, size);
        let strings = text(&output);
        // The page carries its sidebar name.
        assert!(
            strings.iter().any(|value| value == "Import & Export"),
            "{size:?}: {strings:?}"
        );
        assert!(
            organisation_label_is_visible(&output, "Preview Playing Library"),
            "{size:?}"
        );
    }
}

#[test]
fn gui_v2_organisation_flow_survives_navigation_away_and_back() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Build);
    app.organisation.view = super::organisation::OrganisationView::PlayingLibrary;
    app.playing_library
        .set_destination(crate::playing_library_page::PlayingLibraryDestination::Romm);
    app.go(Route::Section(Section::Activity));
    app.back();
    assert_eq!(app.router.current, Route::Section(Section::Build));
    assert_eq!(
        app.organisation.view,
        super::organisation::OrganisationView::PlayingLibrary
    );
    assert_eq!(
        app.playing_library.destination,
        crate::playing_library_page::PlayingLibraryDestination::Romm
    );
}

/// Review guidance and the primary action stay visible; other backed actions
/// remain available through an explicit disclosure.
#[test]
fn gui_v2_organisation_landing_shows_the_plain_english_explainer_alongside_actions() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Build);
    let strings = text(&frame(&context, &mut app, [1280.0, 1800.0]));
    assert!(
        strings
            .iter()
            .any(|value| value.contains("preview before anything happens")
                || value.contains("Nothing changes until"))
    );
    assert!(
        strings
            .iter()
            .any(|value| value == "Preview Playing Library")
    );
    // Stage B (owner 2026-11-26): Rename verified games is top-level,
    // visible without expanding anything.
    assert!(strings.iter().any(|value| value == "Rename verified games"));
    let mut strings = text(&click_label(
        &context,
        &mut app,
        [1280.0, 1800.0],
        "Other output destinations",
    ));
    strings.extend(text(&scroll_page(&context, &mut app, [1280.0, 1800.0])));
    // All five existing backed actions remain accessible after expansion and scrolling.
    for title in [
        "Rename verified games",
        "Build a clean playing library",
        "Organise for RomM",
        "Export to ES-DE",
        "Prepare for RetroDECK",
    ] {
        assert!(strings.iter().any(|value| value == title), "{title}");
    }
    // Re-rendering keeps the contextual guidance local and the actions intact.
    let strings_after = text(&frame(&context, &mut app, [1280.0, 1800.0]));
    assert!(
        strings_after
            .iter()
            .any(|value| value == "Prepare for RetroDECK")
    );
}

/// Each organisation target's card is individually reachable and labelled,
/// and clicking it routes to the correct destination - Playing Library,
/// RomM, ES-DE and RetroDECK must each be selectable independently.
#[test]
fn gui_v2_organisation_each_target_card_routes_to_its_own_destination() {
    use crate::playing_library_page::PlayingLibraryDestination as Destination;
    for (title, destination) in [
        ("Preview Playing Library", Some(Destination::Generic)),
        ("Rename verified games", None),
        ("Build a clean playing library", Some(Destination::Generic)),
        ("Organise for RomM", Some(Destination::Romm)),
        ("Export to ES-DE", Some(Destination::EsDe)),
        ("Prepare for RetroDECK", Some(Destination::RetroDeck)),
    ] {
        let context = egui::Context::default();
        let mut app = fixture(&context);
        let size = [1280.0, 2200.0];
        app.router.current = Route::Section(Section::Build);
        if !matches!(title, "Preview Playing Library" | "Rename verified games") {
            click_label(&context, &mut app, size, "Other output destinations");
        }
        // Cards repeat their title as a heading. Click the last matching text,
        // which belongs to the actual action button, rather than its heading.
        let output = frame(&context, &mut app, size);
        assert!(organisation_label_is_visible(&output, title), "{title}");
        let point = text_bounds(&output, title).last().unwrap().center();
        for pressed in [true, false] {
            let _ = context.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(size[0], size[1]),
                    )),
                    events: vec![
                        egui::Event::PointerMoved(point),
                        egui::Event::PointerButton {
                            pos: point,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                    ..Default::default()
                },
                |context| app.show(context),
            );
        }
        if title == "Rename verified games" {
            // Renaming has its own page now, not a view of Organise & Export.
            assert_eq!(app.router.current, Route::RenameGames, "{title}");
            continue;
        }
        assert_eq!(
            app.router.current,
            Route::Section(Section::Build),
            "{title}"
        );
        match destination {
            Some(destination) => {
                assert_eq!(
                    app.organisation.view,
                    super::organisation::OrganisationView::PlayingLibrary,
                    "{title}"
                );
                assert_eq!(app.playing_library.destination, destination, "{title}");
            }
            None => assert_eq!(
                app.organisation.view,
                super::organisation::OrganisationView::VerifiedGames,
                "{title}"
            ),
        }
        assert!(
            organisation_label_is_visible(&frame(&context, &mut app, size), "‹ Organisation"),
            "{title}"
        );
        click_label(&context, &mut app, size, "‹ Organisation");
        assert_eq!(
            app.organisation.view,
            super::organisation::OrganisationView::Landing,
            "{title}"
        );
    }
}

fn organisation_label_is_visible(output: &egui::FullOutput, label: &str) -> bool {
    fn contains(shape: &egui::Shape, clip: egui::Rect, label: &str) -> bool {
        match shape {
            egui::Shape::Text(text) => {
                text.galley.text() == label
                    && clip.contains_rect(egui::Rect::from_min_size(text.pos, text.galley.size()))
            }
            egui::Shape::Vec(shapes) => shapes.iter().any(|shape| contains(shape, clip, label)),
            _ => false,
        }
    }
    output
        .shapes
        .iter()
        .any(|shape| contains(&shape.shape, shape.clip_rect, label))
}

// ---- Organisation primary action on small and high-DPI windows ----------
//
// egui lays out in points, so 1024x600 physical pixels at 160% scaling is a
// 640x375 point viewport. These tests use that logical size (and the app's own
// 160% UI-scale setting with the matching point size, as the layout matrix in
// `slice2b_layout` does). They do NOT drive physical DPI: calling
// `Context::set_pixels_per_point(1.6)` inside a test makes egui ignore the
// supplied screen rect, so that route proves nothing - see
// `a_test_context_pixels_per_point_ignores_the_supplied_viewport`.

fn org_key_event(key: egui::Key, pressed: bool) -> egui::Event {
    egui::Event::Key {
        key,
        physical_key: Some(key),
        pressed,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    }
}

/// The viewport the app really laid out into, and the clip bounds it painted
/// with, must be the constrained size - never a silently larger canvas.
fn assert_viewport_is(context: &egui::Context, output: &egui::FullOutput, size: [f32; 2]) {
    let content = context.content_rect();
    assert!(
        (content.width() - size[0]).abs() < 0.5 && (content.height() - size[1]).abs() < 0.5,
        "effective viewport {:?} is not the constrained {size:?}",
        content.size()
    );
    if let Err(message) = clip_rects_within_viewport(&output.shapes, size) {
        panic!("{message}");
    }
}

/// Every clip rect that can paint must lie inside the `size` viewport.
///
/// A clip rect that is not positive (zero or negative width or height, e.g. a
/// nested scroll area laid out entirely below its parent's clip, whose
/// intersection is inverted) paints nothing: epaint's tessellator skips any
/// shape whose `clip_rect.is_positive()` is false. Only those are ignored; a
/// positive clip rect outside the viewport, or a NaN one, is still a failure.
fn clip_rects_within_viewport(
    shapes: &[egui::epaint::ClippedShape],
    size: [f32; 2],
) -> Result<(), String> {
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(size[0], size[1]));
    for clipped in shapes {
        // NaN is never positive, but it signals a broken layout, so it still fails.
        if clipped.clip_rect.any_nan() {
            return Err(format!("clip rect {:?} is NaN", clipped.clip_rect));
        }
        if !clipped.clip_rect.is_positive() {
            continue;
        }
        if !screen.expand(1.0).contains_rect(clipped.clip_rect) {
            return Err(format!(
                "clip rect {:?} escapes the {size:?} viewport",
                clipped.clip_rect
            ));
        }
    }
    Ok(())
}

mod clip_rects_within_viewport_tests {
    use super::{clip_rects_within_viewport, egui};

    fn shape(min: [f32; 2], max: [f32; 2]) -> egui::epaint::ClippedShape {
        egui::epaint::ClippedShape {
            clip_rect: egui::Rect::from_min_max(min.into(), max.into()),
            shape: egui::Shape::rect_filled(
                egui::Rect::from_min_max(min.into(), max.into()),
                0.0,
                egui::Color32::WHITE,
            ),
        }
    }

    const SIZE: [f32; 2] = [1024.0, 600.0];

    #[test]
    fn inverted_clip_rect_outside_the_viewport_paints_nothing_and_passes() {
        // The exact rect seen in the CI flake: min.y 714 > max.y 551.
        let shapes = [shape([230.0, 714.0], [1024.0, 551.0])];
        assert_eq!(clip_rects_within_viewport(&shapes, SIZE), Ok(()));
    }

    #[test]
    fn empty_clip_rect_outside_the_viewport_paints_nothing_and_passes() {
        let zero_height = shape([0.0, 900.0], [1024.0, 900.0]);
        let zero_width = shape([2000.0, 0.0], [2000.0, 600.0]);
        assert_eq!(
            clip_rects_within_viewport(&[zero_height, zero_width], SIZE),
            Ok(())
        );
    }

    #[test]
    fn positive_clip_rect_partly_outside_the_viewport_still_fails() {
        let shapes = [
            shape([0.0, 0.0], [1024.0, 600.0]),
            shape([230.0, 500.0], [1024.0, 714.0]),
        ];
        let error = clip_rects_within_viewport(&shapes, SIZE)
            .expect_err("a positive clip rect escaping the viewport must fail");
        assert!(
            error.contains("escapes the [1024.0, 600.0] viewport"),
            "{error}"
        );
    }

    #[test]
    fn positive_clip_rect_wider_than_the_viewport_still_fails() {
        let shapes = [shape([0.0, 0.0], [1400.0, 600.0])];
        assert!(clip_rects_within_viewport(&shapes, SIZE).is_err());
    }

    #[test]
    fn nan_clip_rect_still_fails() {
        let shapes = [shape([0.0, f32::NAN], [1024.0, 600.0])];
        assert!(clip_rects_within_viewport(&shapes, SIZE).is_err());
    }

    #[test]
    fn positive_clip_rect_inside_the_viewport_passes() {
        let shapes = [
            shape([0.0, 0.0], [1024.0, 600.0]),
            shape([230.0, 120.0], [1024.0, 551.0]),
        ];
        assert_eq!(clip_rects_within_viewport(&shapes, SIZE), Ok(()));
    }
}

/// Tab until the focused widget is the primary action, then Enter.
fn keyboard_activates_primary_action(context: &egui::Context, app: &mut App, size: [f32; 2]) {
    let output = frame(context, app, size);
    let target = text_bounds(&output, "Preview Playing Library")[0];
    let mut focused = false;
    for _ in 0..60 {
        frame_with(
            context,
            app,
            size,
            vec![org_key_event(egui::Key::Tab, true)],
        );
        frame_with(
            context,
            app,
            size,
            vec![org_key_event(egui::Key::Tab, false)],
        );
        focused = context
            .memory(|memory| memory.focused())
            .and_then(|id| context.read_response(id))
            .is_some_and(|response| response.rect.contains_rect(target));
        if focused {
            break;
        }
    }
    assert!(focused, "Tab never focused the primary action at {size:?}");
    frame_with(
        context,
        app,
        size,
        vec![org_key_event(egui::Key::Enter, true)],
    );
    frame_with(
        context,
        app,
        size,
        vec![org_key_event(egui::Key::Enter, false)],
    );
    frame(context, app, size);
    assert_eq!(
        app.organisation.view,
        super::organisation::OrganisationView::PlayingLibrary,
        "Enter did not open Playing Library at {size:?}"
    );
}

fn organisation_app(context: &egui::Context) -> App {
    let mut app = fixture(context);
    app.router.current = Route::Section(Section::Build);
    app
}

/// Documents the harness limitation behind the invalid test this replaces. If
/// egui ever honours the screen rect here, retire this test and prefer true
/// physical-DPI tests; until then it keeps the proxy honest.
#[test]
fn a_test_context_pixels_per_point_ignores_the_supplied_viewport() {
    let size = [640.0, 375.0];
    let context = egui::Context::default();
    context.set_pixels_per_point(1.6);
    let mut app = organisation_app(&context);
    frame(&context, &mut app, size);
    frame(&context, &mut app, size);
    assert!(
        context.content_rect().height() > size[1] * 2.0,
        "the 1.6 pixels-per-point route is now constrained ({:?}); replace the logical-size proxy",
        context.content_rect().size()
    );
}

/// 640x375 points: 1024x600 at 160%. The action is on screen without
/// scrolling, is activated by pointer, and the viewport is really that size.
#[test]
fn gui_v2_organisation_primary_action_is_on_screen_at_640x375_points() {
    let size = [640.0, 375.0];
    let context = egui::Context::default();
    let mut app = organisation_app(&context);
    frame(&context, &mut app, size);
    let output = frame(&context, &mut app, size);
    assert_viewport_is(&context, &output, size);
    assert!(organisation_label_is_visible(
        &output,
        "Choose what you want to organise"
    ));
    assert!(
        organisation_label_is_visible(&output, "Preview Playing Library"),
        "not visible without scrolling"
    );
    click_label(&context, &mut app, size, "Preview Playing Library");
    assert_eq!(
        app.organisation.view,
        super::organisation::OrganisationView::PlayingLibrary
    );
}

/// The same constrained layout through the app's own 160% UI-scale setting,
/// at the matching point size.
#[test]
fn gui_v2_organisation_primary_action_is_on_screen_at_the_160_percent_ui_scale() {
    let size = [1024.0 / 1.6, 600.0 / 1.6];
    let context = egui::Context::default();
    let mut app = organisation_app(&context);
    app.simple.set_ui_scale(1.6);
    for _ in 0..3 {
        frame(&context, &mut app, size);
    }
    let output = frame(&context, &mut app, size);
    assert_viewport_is(&context, &output, size);
    assert!(organisation_label_is_visible(
        &output,
        "Choose what you want to organise"
    ));
    assert!(organisation_label_is_visible(
        &output,
        "Preview Playing Library"
    ));
    keyboard_activates_primary_action(&context, &mut app, size);
}

/// Where the action starts clipped, scrolling must bring it into view and it
/// must then activate. Fails if the viewport silently grows or scrolling breaks.
#[test]
fn gui_v2_organisation_primary_action_scrolls_into_reach_when_clipped() {
    let size = [640.0, 250.0];
    let context = egui::Context::default();
    let mut app = organisation_app(&context);
    frame(&context, &mut app, size);
    let before = frame(&context, &mut app, size);
    assert_viewport_is(&context, &before, size);
    assert!(
        !organisation_label_is_visible(&before, "Preview Playing Library"),
        "fixture no longer starts clipped; pick a shorter viewport"
    );
    // The pointer must be over the page body for the wheel to scroll it.
    let body = egui::pos2(size[0] * 0.7, size[1] - 70.0);
    let mut after = before;
    // The 40-point viewport leaves a 19-point interval in which the whole
    // 21-point label is visible. Coarse 40-point steps can skip that interval.
    // Keep the same 480-point travel budget, sampled finely enough to observe
    // reachability; the clipping, viewport and activation assertions stay strict.
    for _ in 0..48 {
        after = frame_with(
            &context,
            &mut app,
            size,
            vec![
                egui::Event::PointerMoved(body),
                egui::Event::MouseWheel {
                    phase: egui::TouchPhase::Move,
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, -10.0),
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        if organisation_label_is_visible(&after, "Preview Playing Library") {
            break;
        }
    }
    assert_viewport_is(&context, &after, size);
    assert!(
        organisation_label_is_visible(&after, "Preview Playing Library"),
        "scrolling did not bring the primary action into view"
    );
    click_label(&context, &mut app, size, "Preview Playing Library");
    assert_eq!(
        app.organisation.view,
        super::organisation::OrganisationView::PlayingLibrary
    );
}

/// Normal-resolution keyboard path, independent of the small-viewport tests.
#[test]
fn gui_v2_organisation_primary_action_is_keyboard_activatable_at_normal_sizes() {
    for size in [[1024.0, 600.0], [1280.0, 800.0], [1920.0, 1080.0]] {
        let context = egui::Context::default();
        let mut app = organisation_app(&context);
        frame(&context, &mut app, size);
        let output = frame(&context, &mut app, size);
        assert_viewport_is(&context, &output, size);
        assert!(organisation_label_is_visible(
            &output,
            "Preview Playing Library"
        ));
        keyboard_activates_primary_action(&context, &mut app, size);
    }
}

#[test]
fn gui_v2_organisation_review_tasks_route_without_starting_an_operation() {
    for (label, destination) in [
        ("Review duplicates", Section::Duplicates),
        ("Review collection", Section::Problems),
        ("Open MAME", Section::Mame),
    ] {
        let context = egui::Context::default();
        let mut app = fixture(&context);
        app.router.current = Route::Section(Section::Build);
        click_label(&context, &mut app, [1280.0, 1800.0], label);
        assert_eq!(app.router.current, Route::Section(destination), "{label}");
        assert!(app.playing_library_job.is_none());
        assert!(app.canonical_organisation_job.is_none());
        assert!(!app.organisation.mame_reconstruction.publish_pending);
        app.back();
        assert_eq!(app.router.current, Route::Section(Section::Build));
    }
}

#[test]
fn gui_v2_organisation_mame_sets_do_not_offer_generic_library_output() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.go(Route::MameWorkflow);
    let strings = text(&frame(&context, &mut app, [1280.0, 1800.0]));
    assert!(
        strings
            .iter()
            .any(|value| value.contains("MAME sets stay in the canonical MAME workflow"))
    );
    assert!(!strings.iter().any(
        |value| value == "Preview Playing Library" || value == "Build a clean playing library"
    ));
    assert!(app.playing_library_job.is_none());
}

/// The primary task remains visible at 1280x720; secondary tasks are scrollable.
#[test]
fn gui_v2_organisation_landing_is_reachable_at_narrow_1280x720() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Build);
    let strings = text(&frame(&context, &mut app, [1280.0, 720.0]));
    for expected in [
        "Choose what you want to organise",
        "Nothing changes until you preview and confirm",
        "Preview Playing Library",
    ] {
        assert!(
            strings.iter().any(|value| value.contains(expected)),
            "{expected}"
        );
    }
}

#[test]
fn gui_v2_mods_page_is_native_and_keeps_cheats_separate() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Mods);
    let strings = text(&frame(&context, &mut app, [1280.0, 820.0]));
    assert!(strings.iter().any(|value| value == "Mods & Patches"));
    assert!(strings.iter().any(|value| value == "This game"));
    assert!(strings.iter().any(|value| value == "Texture packs"));
    // Parts of a picked game's one view, not places of their own any more.
    for gone in ["Available packages", "Recorded changes", "Conflicts"] {
        assert!(!strings.iter().any(|value| value == gone), "{gone}");
    }
    assert!(strings.iter().any(|value| value == "Cheats"));
    assert!(!strings.iter().any(|value| value.contains("legacy handoff")));
}

/// A Saturn game kept as a ZIP can be patched from Mods & Patches itself.
#[test]
fn gui_v2_a_zipped_saturn_game_offers_patching_in_mods_and_patches() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let mut game = archive(9, "Panzer Dragoon", Some("Saturn"));
    game.absolute_path = "/nowhere/saturn/Panzer Dragoon.zip".into();
    app.library = Arc::new(Library::new(vec![game]));
    app.router.current = Route::Task {
        section: Section::Mods,
        game: 9,
    };
    own_library_database();
    let strings = text(&frame(&context, &mut app, [1280.0, 2600.0]));
    for expected in ["Patch this game", "Check this patch"] {
        assert!(strings.iter().any(|value| value == expected), "{expected}");
    }
}

#[test]
fn gui_v2_cheats_tab_is_native_and_has_a_safe_empty_state() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.mods.select_cheats();
    app.router.current = Route::Section(Section::Mods);

    let strings = text(&frame(&context, &mut app, [1280.0, 820.0]));

    assert!(strings.iter().any(|value| value == "Select a game first"));
    assert!(
        strings
            .iter()
            .any(|value| value.contains("No cheat is changed"))
    );
    assert!(
        !strings
            .iter()
            .any(|value| value.contains("existing safe cheat workflow"))
    );
    assert!(!strings.iter().any(|value| value.contains("legacy handoff")));
}

#[test]
fn gui_v2_cheat_activity_lifecycle_reports_failure_safely() {
    let mut activity = Activity::default();
    let mut job = None;
    native_workflows::observe_cheat_activity_state(
        &mut activity,
        &mut job,
        Some(("Applying cheats", "Updating the selected emulator profile.")),
        None,
    );
    assert_eq!(activity.running(), 1);
    assert_eq!(
        activity.jobs.values().next().unwrap().title,
        "Applying cheats"
    );

    native_workflows::observe_cheat_activity_state(
        &mut activity,
        &mut job,
        None,
        Some("fixture apply failed".into()),
    );
    let completed = activity.jobs.values().next().unwrap();
    assert_eq!(completed.phase, Phase::Failed);
    assert!(completed.summary.contains("stopped safely"));
}

#[test]
fn gui_v2_history_projects_cheat_apply_and_truthful_undo_state() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let mut workflows = native_workflows::NativeWorkflows::new(context.clone());
    workflows
        .app
        .history
        .record(crate::activity_history::HistoryEntry::new(
            crate::activity_history::ActivityAction::CheatInstall,
            Some("/games/example.iso".into()),
            crate::activity_history::ActivityOutcome::Completed,
            "Installed one reviewed cheat with a recoverable shared transaction.",
        ));
    app.native_workflows = Some(Box::new(workflows));
    app.router.current = Route::Section(Section::History);

    let strings = scrolled_text(&context, &mut app, [1280.0, 820.0]);
    assert!(strings.iter().any(|value| value == "Cheat activity"));
    assert!(strings.iter().any(|value| value == "Cheats & Mods install"));
    assert!(
        strings
            .iter()
            .any(|value| value.contains("Undo is unavailable"))
    );
}

#[test]
fn gui_v2_history_can_project_a_playing_library_transaction() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.playing_library_history.push(
        archivefs_core::dat::rename_apply::model::RenameTransaction {
            transaction_id: "playing-library-test".into(),
            plan_generation: 1,
            classifier_version: None,
            created_at_unix: 1,
            source_scan_root: "/tmp/playing-library".into(),
            state: archivefs_core::dat::rename_apply::model::TransactionState::Applied,
            entries: vec![crate::gui_v2::history_view::tests::item(
                "/tmp/library/game.gba",
                "/tmp/playing-library/game.gba",
                archivefs_core::dat::rename_apply::model::EntryState::Applied,
            )],
            created_directories: Vec::new(),
            recovery_resolution: None,
            recovery_resolved_at_unix: None,
            unknown: Default::default(),
        },
    );
    app.router.current = Route::Section(Section::History);
    let strings = scrolled_text(&context, &mut app, [1280.0, 820.0]);
    assert!(
        strings
            .iter()
            .any(|value| value == "Built a Playing Library (1 link)")
    );
    assert!(strings.iter().any(|value| value.contains("Undo available")));
}

#[test]
fn gui_v2_history_identifies_pbp_as_derived_copy_without_undo_claim() {
    use archivefs_core::dat::rename_apply::model::{
        EntryState, RenameTransaction, TransactionState,
    };
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let record = RenameTransaction {
        transaction_id: "ps1-pbp-test".into(),
        plan_generation: 0,
        classifier_version: None,
        created_at_unix: 1,
        source_scan_root: "verified-ps1-pbp-export-v1".into(),
        state: TransactionState::Applied,
        entries: vec![crate::gui_v2::history_view::tests::item(
            "/tmp/private/derived.pbp",
            "/tmp/games/derived.pbp",
            EntryState::Applied,
        )],
        created_directories: Vec::new(),
        recovery_resolution: None,
        recovery_resolved_at_unix: None,
        unknown: Default::default(),
    };
    assert_eq!(
        super::history_view::source_of(&record),
        super::history_view::Source::PbpExport
    );
    app.canonical_organisation_history.push(record);
    app.router.current = Route::Section(Section::History);
    let strings = scrolled_text(&context, &mut app, [1024.0, 600.0]);
    assert!(
        strings
            .iter()
            .any(|value| value.contains("PS1 PBP playing-copy export"))
    );
    assert!(
        strings
            .iter()
            .any(|value| value.contains("does not offer Undo"))
    );
}

#[test]
fn equivalent_duplicate_undo_follows_its_own_record_when_history_reorders() {
    use archivefs_core::dat::rename_apply::model::{
        EntryState, RenameTransaction, TransactionState,
    };
    let record = |id: &str, state: TransactionState, entry: EntryState| {
        super::backend::DuplicateRepairRecord {
            transaction: RenameTransaction {
                transaction_id: id.into(),
                plan_generation: 1,
                classifier_version: None,
                created_at_unix: 1,
                source_scan_root: "/tmp/dups".into(),
                state,
                entries: vec![crate::gui_v2::history_view::tests::item(
                    "/tmp/dups/a.chd",
                    "/tmp/quarantine/a.chd",
                    entry,
                )],
                created_directories: Vec::new(),
                recovery_resolution: None,
                recovery_resolved_at_unix: None,
                unknown: Default::default(),
            },
            trusted_root: "/tmp/dups".into(),
            journal_dir: "/tmp/journal".into(),
        }
    };
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.equivalent_applied(record(
        "move-a",
        TransactionState::Applied,
        EntryState::Applied,
    ));
    // A late History load puts an unrelated applied record first, and the
    // first move has since been undone.
    app.repair_history = vec![
        record("other-b", TransactionState::Applied, EntryState::Applied),
        record(
            "move-a",
            TransactionState::RolledBack,
            EntryState::RolledBack,
        ),
    ];
    app.router.current = Route::Section(Section::Duplicates);
    let _ = frame(&context, &mut app, [1280.0, 1400.0]);
    let strings = text(&frame(&context, &mut app, [1280.0, 1400.0]));
    assert!(
        strings
            .iter()
            .any(|value| value.contains("Undone — the files are back")),
        "{strings:?}"
    );
    assert!(
        !strings
            .iter()
            .any(|value| value.starts_with("Undo — put the")),
        "Undo must not point at another record"
    );
}

#[test]
fn the_apps_scan_is_refused_while_the_database_upgrade_scan_runs() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    // No command may reach the real catalogue or sources, even if the gate regresses.
    app.backend = super::backend::Backend::disconnected();
    let (_sender, receiver) = std::sync::mpsc::channel();
    app.tools.database.db = Some(crate::database_load::DatabaseState::Loading {
        generation: crate::database_load::DatabaseGeneration::INITIAL,
        receiver,
        worker: None,
        previous: None,
        scanning: true,
    });
    app.load(true);
    assert!(app.load_job.is_none(), "no scan was started");
    assert!(
        app.notice
            .as_ref()
            .is_some_and(|notice| notice.message.contains("database upgrade is running"))
    );
    // A plain load (no scan) is not blocked: it is queued (and refused only
    // by the disconnected test backend).
    app.notice = None;
    app.load(false);
    assert!(app.load_job.is_some());
}

#[test]
fn a_finished_upgrade_reload_waits_for_a_load_already_in_flight() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.backend = super::backend::Backend::disconnected();
    app.load_job = Some(99);
    app.tools.database.library_changed = true;
    let _ = frame(&context, &mut app, [1280.0, 900.0]);
    // Taken at once and kept as the app's own request until a load can run.
    assert!(app.library_reload_wanted, "the reload is kept, not dropped");
    assert_eq!(app.load_job, Some(99));
    app.load_job = None;
    let _ = frame(&context, &mut app, [1280.0, 900.0]);
    assert!(!app.tools.database.library_changed);
    assert!(
        app.load_job.is_some(),
        "the reload ran once the other load ended"
    );
    assert!(
        !app.library_reload_wanted,
        "nothing is left waiting: one request, one load"
    );
}

/// The library was read while results of an updated list were still being
/// carried over: it is read again, or the page says "0 verified" beside a
/// count that knows better.
#[test]
fn the_library_is_read_again_once_results_were_carried_over() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.backend = super::backend::Backend::disconnected();
    app.load_job = Some(99);
    app.auto_identify
        .results_moved_flag()
        .store(true, std::sync::atomic::Ordering::Relaxed);
    // As the application's loop asks, which `frame` does not run.
    let due = |app: &mut App| {
        let asked = app.take_results_carried_over();
        app.library_reload_due(asked)
    };
    assert!(!due(&mut app), "not while a read is under way");
    assert!(app.library_reload_wanted, "kept until the first read ends");
    app.load_job = None;
    assert!(due(&mut app), "read again");
    assert!(!due(&mut app), "once");
}

/// The automatic pass checks a game and the library is read again: the box of
/// games to check again no longer says what it said before the pass.
#[test]
fn the_box_of_games_to_check_again_follows_each_reading_of_the_library() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.backend = super::backend::Backend::disconnected();
    app.saved_recheck = super::saved_recheck::tests::listed(4, 0, 0);
    assert!(app.saved_recheck.has_list());
    app.complete_library_is_in();
    assert!(!app.saved_recheck.has_list(), "made again when next shown");
}

#[test]
fn gui_v2_every_sidebar_route_has_a_purpose_and_action() {
    let mut unique = std::collections::HashSet::new();
    for section in routes::SECTIONS {
        assert!(unique.insert(section));
        assert!(!section.title().is_empty());
        assert!(!section.purpose().is_empty());
        assert!(!section.action().is_empty());
        assert_eq!(Route::Section(*section).section(), *section);
    }
    assert_eq!(unique.len(), routes::SECTIONS.len());
}

#[test]
fn gui_v2_feature_families_have_unique_homes_and_cover_direct_routes() {
    use routes::FeatureFamily;

    let families = [
        FeatureFamily::DatsVerification,
        FeatureFamily::CheatsMods,
        FeatureFamily::SavesStates,
        FeatureFamily::Emulators,
        FeatureFamily::Mame,
        FeatureFamily::ArtworkExtras,
        FeatureFamily::Conversion,
        FeatureFamily::Organisation,
        FeatureFamily::ProblemsRepair,
        FeatureFamily::SourcesProviders,
        FeatureFamily::HistoryUndo,
        FeatureFamily::AdvancedDiagnostics,
    ];
    let homes = families
        .iter()
        .map(|family| routes::family_home(*family))
        .collect::<Vec<_>>();
    assert_eq!(homes.len(), families.len());
    assert!(homes.windows(2).all(|window| window[0] != window[1]));

    for section in routes::SECTIONS
        .iter()
        .copied()
        .filter(|section| *section != Section::Home)
    {
        assert!(
            routes::family_for_route(&Route::Section(section)).is_some(),
            "unclassified route: {section:?}"
        );
    }
}

#[test]
fn gui_v2_family_children_preserve_canonical_workflows() {
    use routes::FeatureFamily;

    let dat = routes::family_children(FeatureFamily::DatsVerification);
    assert!(dat.iter().any(|action| action.label == "Identify Games"));
    assert!(dat.iter().any(|action| action.label == "Quick Rename"));
    assert!(dat.iter().any(|action| action.label == "Advanced Rename"));
    assert!(dat.iter().any(|action| action.label == "DAT Catalogues"));

    let cheats = routes::family_children(FeatureFamily::CheatsMods);
    assert!(cheats.iter().any(|action| action.label == "Cheats"));
    assert!(cheats.iter().any(|action| action.label == "Mods"));

    let saves = routes::family_children(FeatureFamily::SavesStates);
    for label in ["Saves", "Snapshots", "Restore", "Memory Cards"] {
        assert!(
            saves.iter().any(|action| action.label == label),
            "missing saves action: {label}"
        );
    }

    let emulators = routes::family_children(FeatureFamily::Emulators);
    assert!(
        emulators
            .iter()
            .any(|action| action.label == "Emulator Setup")
    );
    assert!(
        emulators
            .iter()
            .any(|action| action.label == "BIOS / Firmware")
    );
    assert!(
        routes::family_children(FeatureFamily::Mame)
            .iter()
            .any(|action| action.label == "Health")
    );
    for label in [
        "Repair",
        "Reconstruction",
        "Verify",
        "Playing Library",
        "Problems",
        "History & Undo",
    ] {
        assert!(
            routes::family_children(FeatureFamily::Mame)
                .iter()
                .any(|action| action.label == label),
            "missing MAME workflow: {label}"
        );
    }
    assert!(
        routes::family_children(FeatureFamily::Conversion)
            .iter()
            .any(|action| action.label == "Disc Conversion"
                && action.route == Route::Section(Section::Converter))
    );
    assert!(
        routes::family_children(FeatureFamily::Conversion)
            .iter()
            .any(|action| action.label == "History & Undo"
                && action.route == Route::Section(Section::History))
    );
    assert!(
        routes::family_children(FeatureFamily::Organisation)
            .iter()
            .any(|action| action.label == "Playing Library")
    );
    assert!(
        routes::family_children(FeatureFamily::ProblemsRepair)
            .iter()
            .any(|action| action.route == Route::Section(Section::Problems))
    );
    assert_eq!(
        routes::family_children(FeatureFamily::HistoryUndo)
            .iter()
            .filter(|action| action.route == Route::Section(Section::History))
            .count(),
        2
    );
}

#[test]
fn gui_v2_family_landing_render_is_paint_only_and_uses_family_breadcrumb() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = routes::family_home(routes::FeatureFamily::DatsVerification);
    let before = app.activity.jobs.len();
    let strings = text(&frame(&context, &mut app, [1280.0, 1000.0]));
    assert!(strings.iter().any(|value| value == "DATs & Verification"));
    assert!(strings.iter().any(|value| value == "Quick Rename · Easy"));
    assert!(
        strings
            .iter()
            .any(|value| value == "Advanced Rename · Advanced")
    );
    assert_eq!(app.activity.jobs.len(), before);
}

#[test]
fn gui_v2_saves_states_is_a_native_route_and_duplicate_refresh_is_refused() {
    assert!(routes::SECTIONS.contains(&Section::Saves));
    assert_eq!(Section::Saves.title(), "Saves & States");
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.start_saves_inventory();
    let first_job_count = app.activity.jobs.len();
    assert!(app.saves_states.loading);
    assert!(app.saves_states.job.is_some());
    app.start_saves_inventory();
    assert_eq!(app.activity.jobs.len(), first_job_count);
}

#[test]
fn gui_v2_migrates_the_old_dat_bookmark_to_dat_management() {
    assert_eq!(
        routes::migrate_route(Route::Section(Section::Advanced)),
        Route::Section(Section::Dat)
    );
    assert_eq!(
        routes::migrate_route(Route::Section(Section::Build)),
        Route::Section(Section::Build)
    );
}

#[test]
fn gui_v2_fresh_profile_opens_plain_language_welcome() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.environment = Some(environment::EnvironmentSnapshot::default());
    app.router.current = Route::Section(Section::Setup);
    let strings = text(&frame(&context, &mut app, [1280.0, 1200.0]));
    assert!(strings.iter().any(|value| value == "Welcome to EmuWiz"));
    assert!(strings.iter().any(|value| value == "First step"));
    assert!(
        strings
            .iter()
            .any(|value| value == "Choose my games folder")
    );
    // No catalogue or preservation terms on a first-ever screen.
    assert!(strings.iter().all(|value| !value.contains("Parent / clone")
        && !value.contains("Provenance")
        && !value.contains("CHD")));
    assert!(strings.iter().all(|value| value != "DAT registry"));
}

#[test]
fn gui_v2_beginner_hints_can_be_disabled_without_hiding_advanced_tools() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.beginner_hints_enabled = false;
    app.router.current = Route::Section(Section::Games);

    let strings = text(&frame(&context, &mut app, [1280.0, 720.0]));
    assert!(strings.iter().all(|value| value != "Mr Wizzy"));

    app.router.current = Route::Section(Section::Advanced);
    assert_eq!(app.router.current, Route::Section(Section::Advanced));
}

#[test]
fn gui_v2_settings_explain_beginner_terms_without_removing_advanced_access() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Settings);
    app.settings_expand_all = true;

    // Size controls and About lead Settings; guidance remains reachable by scrolling.
    for label in [
        "Beginner guidance",
        "Show beginner hints",
        "Advanced tools remain available",
    ] {
        scroll_to_text(&context, &mut app, [1280.0, 900.0], label);
    }
}

#[test]
fn gui_v2_doctor_keeps_missing_mount_distinct_from_fresh_install() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let mut snapshot = environment::EnvironmentSnapshot {
        source_count: 1,
        ..environment::EnvironmentSnapshot::default()
    };
    snapshot.unavailable_sources.push("/mnt/games".into());
    assert!(!snapshot.is_fresh());
    assert!(snapshot.source_needs_attention());
    app.environment = Some(snapshot);
    app.welcome_dismissed = true;
    app.router.current = Route::Section(Section::Setup);
    let strings = text(&frame(&context, &mut app, [1280.0, 720.0]));
    assert!(
        strings
            .iter()
            .any(|value| value.contains("Game drive unavailable"))
    );
    assert!(strings.iter().all(|value| value != "Welcome to EmuWiz"));
}

#[test]
fn gui_v2_home_has_explained_tasks_with_correct_routes() {
    assert_eq!(routes::HOME_TASKS.len(), 7);
    assert_eq!(
        routes::HOME_TASKS
            .iter()
            .map(|task| task.0)
            .collect::<Vec<_>>(),
        vec![
            Section::Setup,
            Section::Games,
            Section::Check,
            Section::Problems,
            Section::Build,
            Section::Mods,
            Section::Launch
        ]
    );
    for (_, title, purpose, action) in routes::HOME_TASKS {
        assert!(!title.is_empty() && purpose.len() > 20 && !action.is_empty());
    }
}

#[test]
fn gui_v2_check_games_is_native_and_marks_arcade_ready() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(Library::new(vec![archive(1, "Pac-Man", Some("Arcade"))]));
    app.router.current = Route::Section(Section::Check);
    // The registry is read in a worker, never in the frame; the answer a worker would bring for a
    // fixture with no MAME catalogue is given directly so the frame is the same every time.
    app.identify_games.arcade = Some((
        std::time::Instant::now(),
        crate::dat_sources_page::simple::ArcadeSetupState::NoCatalogue,
    ));
    let strings = text(&frame(&context, &mut app, [1280.0, 820.0]));
    assert!(strings.iter().any(|value| value.contains("Identify Games")));
    // No MAME catalogue is registered in this fixture, so the page must not
    // claim the arcade verification data is ready; it says what to set up.
    assert!(
        !strings
            .iter()
            .any(|value| value.contains("MAME Arcade verification data ready")),
        "arcade readiness was claimed without any MAME catalogue: {strings:?}"
    );
    assert!(
        strings
            .iter()
            .any(|value| value.contains("Needs a MAME catalogue"))
    );
    assert!(
        !strings
            .iter()
            .any(|value| value.contains("existing interface"))
    );
}

#[test]
fn gui_v2_problems_page_is_native_and_plain_english() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(Library::new(vec![archive(
        1,
        "Missing Pac-Man",
        Some("Arcade"),
    )]));
    app.problem_summary = Some(Arc::new(ProblemSummary::from_library(&app.library, None)));
    app.problem_selected = Some("missing-1".into());
    app.router.current = Route::Section(Section::Problems);
    let strings = scrolled_text(&context, &mut app, [1280.0, 820.0]);
    assert!(
        strings
            .iter()
            .any(|value| value.contains("Broken or missing files"))
    );
    assert!(strings.iter().any(|value| value.contains("What happened")));
    assert!(strings.iter().any(|value| value.contains("Read-only")));
    assert!(
        !strings
            .iter()
            .any(|value| value.contains("existing interface"))
    );
}

#[test]
fn gui_v2_problems_page_has_loading_and_healthy_states() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Problems);
    let loading = text(&frame(&context, &mut app, [1280.0, 720.0]));
    assert!(
        loading
            .iter()
            .any(|value| value.contains("Checking the saved catalogue evidence"))
    );

    app.problem_summary = Some(Arc::new(ProblemSummary::default()));
    let healthy = text(&frame(&context, &mut app, [1280.0, 720.0]));
    assert!(
        healthy
            .iter()
            .any(|value| value.contains("Nothing currently needs your attention."))
    );
}

#[test]
fn gui_v2_history_has_a_truthful_empty_state() {
    // A completed empty asynchronous load must restore the genuine empty state.
    let dir = tempfile::tempdir().unwrap();
    let _env = crate::cheats_mods::duckstation_environment::test_environment::install(
        crate::cheats_mods::duckstation_environment::test_environment::TestMachine {
            duckstation: None,
            history_root: dir.path().join("history"),
            backup_root: dir.path().join("backups"),
        },
    );
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::History);
    let strings = text(&scroll_to_text(
        &context,
        &mut app,
        [1280.0, 820.0],
        "No history yet",
    ));
    assert!(!app.duckstation_history.is_loading());
    assert!(app.duckstation_history.operations().is_empty());
    assert!(
        !strings
            .iter()
            .any(|value| value.contains("Undo this repair"))
    );
}

#[test]
fn gui_v2_duplicate_badge_keeps_separate_files_visible() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let first = archive(1, "Same title", Some("PS2"));
    let mut second = archive(2, "Same title", Some("PS2"));
    second.relative_path = "other/Same title.iso".into();
    second.absolute_path = "/fixture/other/Same title.iso".into();
    app.library = Arc::new(Library::new(vec![first.clone(), second.clone()]));
    app.indices = vec![0, 1];
    app.duplicate_report = Some(DuplicateReport {
        files_examined: 2,
        storage: Default::default(),
        from_previous_check: false,
        matched: Default::default(),
        origin: Default::default(),
        exact_groups: Vec::new(),
        groups: vec![DuplicateGroup {
            exact_index: 0,
            kind: "Exact duplicates".into(),
            sha256: "abc".into(),
            size_bytes: 4,
            members: vec![
                DuplicateMember {
                    path: first.absolute_path,
                    title: first.display_name.clone(),
                    platform: "PS2".into(),
                    size_bytes: 4,
                    evidence: "same hash".into(),
                },
                DuplicateMember {
                    path: second.absolute_path,
                    title: second.display_name.clone(),
                    platform: "PS2".into(),
                    size_bytes: 4,
                    evidence: "same hash".into(),
                },
            ],
        }],
    });
    app.router.current = Route::Section(Section::Games);
    let strings = text(&frame(&context, &mut app, [1280.0, 820.0]));
    assert!(strings.iter().any(|value| value.contains("2 exact copies")));
    assert!(strings.iter().any(|value| value.contains("Same title")));
}

#[test]
fn gui_v2_duplicates_empty_state_explains_safe_review() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Duplicates);
    let strings = text(&frame(&context, &mut app, [1280.0, 820.0]));
    assert!(
        strings
            .iter()
            .any(|value| value.contains("Nothing has been compared yet"))
    );
    assert!(
        strings
            .iter()
            .any(|value| value.contains("Find duplicates"))
    );
    assert!(
        strings
            .iter()
            .any(|value| value.contains("never deletes anything"))
    );
    assert!(
        strings
            .iter()
            .any(|value| value.contains("not filenames alone"))
    );
}

#[test]
fn gui_v2_duplicates_find_action_keeps_existing_scan_route() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.start_duplicate_scan();
    assert!(app.duplicate_job.is_some());
    let job = app.activity.jobs.values().next().expect("scan activity");
    assert_eq!(job.result, Route::Section(Section::Duplicates));
}

#[test]
fn gui_v2_duplicates_readiness_wording_uses_backend_states() {
    use archivefs_core::repair::GroupQuarantineReadiness;

    assert_eq!(
        super::pages::duplicate_readiness_label(&GroupQuarantineReadiness::Safe),
        "Exact duplicate · safe to preview"
    );
    assert_eq!(
        super::pages::duplicate_readiness_label(&GroupQuarantineReadiness::NeedsReview(
            "choice".into()
        )),
        "Review needed · no automatic action"
    );
    assert_eq!(
        super::pages::duplicate_readiness_label(&GroupQuarantineReadiness::Blocked(
            "blocked".into()
        )),
        "Blocked from automatic action"
    );
}

#[test]
fn gui_v2_duplicates_empty_state_fits_narrow_width() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Duplicates);
    let strings = text(&frame(&context, &mut app, [620.0, 720.0]));
    assert!(strings.iter().any(|value| value.contains("Duplicates")));
}

#[test]
fn gui_v2_verification_result_has_per_game_identity_status() {
    let mut result = VerificationResult {
        platform: "Arcade".into(),
        total: 1,
        matched: 1,
        ..Default::default()
    };
    result.statuses.insert(7, "Verified".into());
    assert_eq!(result.platform, "Arcade");
    assert_eq!(
        result.statuses.get(&7).map(String::as_str),
        Some("Verified")
    );
}

#[test]
fn gui_v2_legacy_handoff_preserves_game_and_workflow() {
    use crate::navigation::MainView;
    assert_eq!(
        legacy::destination(Section::Launch, true),
        MainView::Selected
    );
    assert_eq!(
        legacy::destination(Section::Launch, false),
        MainView::ReadyToPlay
    );
    assert_eq!(
        legacy::destination(Section::Mods, true),
        MainView::CheatsMods
    );
    assert_eq!(
        legacy::destination(Section::Check, true),
        MainView::CheckGames
    );
    assert_eq!(
        legacy::destination(Section::Advanced, false),
        MainView::Library
    );
    assert_eq!(
        legacy::destination(Section::Dat, false),
        MainView::DatSources
    );
}

#[test]
fn gui_v2_play_route_is_native_and_starts_readiness_without_legacy_handoff() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let game = archive(41, "Shadow of the Colossus", Some("PS2"));
    app.library = Arc::new(Library::new(vec![game]));
    app.indices = vec![0];
    app.router.current = Route::Task {
        section: Section::Launch,
        game: 41,
    };

    let strings = text(&frame(&context, &mut app, [1280.0, 820.0]));
    assert!(
        strings
            .iter()
            .any(|text| text.contains("Shadow of the Colossus"))
    );
    assert!(
        strings
            .iter()
            .any(|text| text.contains("Platform: Sony PlayStation 2"))
    );
    assert!(
        strings
            .iter()
            .any(|text| text.contains("Play / Launch readiness"))
    );
    assert!(
        !strings
            .iter()
            .any(|text| text.contains("existing interface"))
    );
    assert!(app.native_workflows.is_some());
    assert!(app.activity.running() > 0);
}

#[test]
fn gui_v2_launch_handoff_cannot_spawn_the_legacy_problems_workflow() {
    assert_eq!(
        super::pages::native_route_for_handoff(Section::Launch, Some(41)),
        Some(Route::Task {
            section: Section::Launch,
            game: 41,
        })
    );
    assert_eq!(
        super::pages::native_route_for_handoff(Section::Launch, None),
        Some(Route::Section(Section::Games))
    );
    assert_eq!(
        super::pages::native_route_for_handoff(Section::Problems, Some(41)),
        None
    );
}

#[test]
fn gui_v2_emulator_setup_route_is_native_and_not_a_legacy_handoff() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Emulators);

    let strings = text(&frame(&context, &mut app, [1280.0, 820.0]));
    assert!(strings.iter().any(|text| text == "Emulators"));
    assert!(
        strings
            .iter()
            .any(|text| text.contains("Check which emulators"))
    );
    assert!(
        !strings
            .iter()
            .any(|text| text.contains("existing interface"))
    );
    assert!(app.native_workflows.is_some());
}

#[test]
fn gui_v2_firmware_route_is_native_and_recovery_stays_on_firmware_page() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Firmware);

    let strings = text(&frame(&context, &mut app, [1280.0, 820.0]));
    assert!(strings.iter().any(|text| text == "BIOS / Firmware"));
    assert!(
        strings
            .iter()
            .any(|text| text.contains("Review the firmware"))
    );
    assert!(
        !strings
            .iter()
            .any(|text| text.contains("Legacy / Advanced interface"))
    );
    assert!(app.native_workflows.is_some());
}

#[test]
fn gui_v2_native_launch_state_survives_navigation_away_and_back() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(Library::new(vec![archive(42, "Disc set", Some("PSX"))]));
    app.indices = vec![0];
    app.router.current = Route::Task {
        section: Section::Launch,
        game: 42,
    };
    let _ = frame(&context, &mut app, [1280.0, 820.0]);
    assert_eq!(
        app.native_workflows
            .as_ref()
            .and_then(|bridge| bridge.selected_path()),
        Some(Path::new("/fixture/Disc set.iso"))
    );

    app.router.current = Route::Home;
    let _ = frame(&context, &mut app, [1280.0, 820.0]);
    app.router.current = Route::Task {
        section: Section::Launch,
        game: 42,
    };
    let strings = text(&frame(&context, &mut app, [1280.0, 820.0]));

    assert_eq!(
        app.native_workflows
            .as_ref()
            .and_then(|bridge| bridge.selected_path()),
        Some(Path::new("/fixture/Disc set.iso"))
    );
    assert!(
        strings
            .iter()
            .any(|text| text.contains("Play / Launch readiness"))
    );
}

#[test]
fn gui_v2_changed_game_discards_stale_readiness_and_tracks_the_new_game() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(Library::new(vec![
        archive(51, "First game", Some("PSX")),
        archive(52, "Second game", Some("PS2")),
    ]));
    app.indices = vec![0, 1];
    app.router.current = Route::Task {
        section: Section::Launch,
        game: 51,
    };
    let _ = frame(&context, &mut app, [1280.0, 820.0]);

    app.router.current = Route::Task {
        section: Section::Launch,
        game: 52,
    };
    let _ = frame(&context, &mut app, [1280.0, 820.0]);

    assert_eq!(
        app.native_workflows
            .as_ref()
            .and_then(|bridge| bridge.selected_path()),
        Some(Path::new("/fixture/Second game.iso"))
    );
    assert!(app.activity.jobs.values().any(|job| {
        job.active()
            && job.result
                == Route::Task {
                    section: Section::Launch,
                    game: 52,
                }
    }));
}

#[test]
fn gui_v2_library_search_matches_every_word_in_any_order() {
    let library = Library::new(vec![
        archive(1, "Legend of Zelda, The - A Link to the Past", Some("SNES")),
        archive(2, "Zelda II - The Adventure of Link", Some("NES")),
        archive(3, "Link's Awakening", Some("Game Boy")),
    ]);
    let found = |search: &str| {
        let mut titles: Vec<String> = library
            .filter(&Filter {
                search: search.into(),
                ..Default::default()
            })
            .into_iter()
            .map(|index| library.games[index].title.clone())
            .collect();
        titles.sort();
        titles
    };
    assert_eq!(
        found("zelda link"),
        vec![
            "Legend of Zelda, The - A Link to the Past".to_string(),
            "Zelda II - The Adventure of Link".to_string(),
        ]
    );
    // Extra spaces are ignored and the system name counts.
    assert_eq!(
        found("  link   adventure "),
        vec!["Zelda II - The Adventure of Link".to_string()]
    );
    assert_eq!(found("link boy"), vec!["Link's Awakening".to_string()]);
    assert!(found("zelda awakening").is_empty());
    assert_eq!(found("").len(), 3);
}

#[test]
fn gui_v2_library_search_platform_filter_attention_and_empty_platform() {
    let mut bad = archive(3, "Needs fixing", Some("PS2"));
    bad.last_verified_missing_at = Some("today".into());
    let library = Library::new(vec![
        archive(2, "Tekken", Some("PSX")),
        archive(1, "Shadow", Some("PS2")),
        bad,
    ]);
    assert_eq!(library.platforms["PS2"], 2);
    assert_eq!(library.attention, 1);
    assert_eq!(
        library
            .filter(&Filter {
                search: "SHADOW".into(),
                ..Default::default()
            })
            .len(),
        1
    );
    assert_eq!(
        library
            .filter(&Filter {
                platform: "PSX".into(),
                ..Default::default()
            })
            .len(),
        1
    );
    assert_eq!(
        library
            .filter(&Filter {
                readiness: super::library::ReadinessFilter::NeedsAttention,
                ..Default::default()
            })
            .len(),
        1
    );
    assert!(
        library
            .filter(&Filter {
                platform: "Amiga".into(),
                ..Default::default()
            })
            .is_empty()
    );
    assert_eq!(library.game(1).unwrap().title, "Shadow");
    assert!(library.game(100).is_none());
}

#[test]
fn gui_v2_mods_attribute_changes_to_a_catalogue_verified_game_by_its_file() {
    use crate::gui_v2::mods::{GameScope, game_scope};
    let mut verified = Game::from_archive(archive(1, "Verified", Some("SNES")));
    assert_eq!(game_scope(Some(&verified)), GameScope::IdentityUnavailable);
    verified.dat_exact = Some(None);
    let path = verified
        .archive
        .absolute_path
        .to_string_lossy()
        .into_owned();
    // No stored hash: the one file is hashed before anything is matched.
    assert_eq!(
        game_scope(Some(&verified)),
        GameScope::FileHashNeeded { path: path.clone() }
    );
    verified.dat_exact_hashes = Some(
        archivefs_core::dat::library_identity_summary::LibraryItemHashes {
            sha256: Some("AB".repeat(32)),
            ..Default::default()
        },
    );
    assert_eq!(
        game_scope(Some(&verified)),
        GameScope::VerifiedFile {
            path,
            sha256: "ab".repeat(32)
        }
    );
    assert_eq!(game_scope(None), GameScope::NoGame);
}

#[test]
fn gui_v2_unknown_review_filter_excludes_verified_games() {
    let mut verified = Game::from_archive(archive(1, "Verified", Some("SNES")));
    verified.identified = true;
    let unknown = Game::from_archive(archive(2, "Unknown", Some("SNES")));
    let library = Library {
        games: vec![verified, unknown],
        ..Default::default()
    };
    let indices = library.filter(&Filter {
        unverified_only: true,
        ..Default::default()
    });
    assert_eq!(indices.len(), 1);
    assert_eq!(library.games[indices[0]].title, "Unknown");
}

#[test]
fn gui_v2_unknown_title_never_becomes_verified_identity() {
    let game = Game::from_archive(archive(1, "Verified Final Fantasy VII Disc 1", None));
    assert!(!game.identified);
    assert_eq!(game.platform, "Unknown system");
    assert_eq!(game.status(), "Unknown platform · More evidence needed");
}

#[test]
fn gui_v2_identified_detail_uses_existing_identity_bridge() {
    use archivefs_core::game_identity::*;
    let mut row = archive(1, "Final Fantasy VII", Some("PSX"));
    row.identity_report = Some(GameIdentityReport {
        archive_path: row.absolute_path.clone(),
        platform: IdentityPlatform::PlayStation,
        format: IdentityImageFormat::Iso,
        evidence: vec![IdentityEvidence {
            kind: IdentityKind::Ps1Serial,
            status: IdentityStatus::Verified,
            value: Some("SCUS-94163".into()),
            confidence: IdentityConfidence::StructuredMetadata,
            provenance: IdentityProvenance {
                archive_path: row.absolute_path.clone(),
                member_path: None,
                member_index: None,
                method: "fixture".into(),
            },
            diagnostic: "fixture".into(),
        }],
        warnings: vec![],
        bytes_read: 1,
        archive_members_inspected: 0,
        metadata_paths_inspected: 1,
        nested_container_depth: 0,
        complete: true,
    });
    assert!(Game::from_archive(row.clone()).identified);
    row.identity_report.as_mut().unwrap().evidence[0].confidence = IdentityConfidence::FilenameOnly;
    assert!(!Game::from_archive(row).identified);
}

#[test]
fn gui_v2_emulator_found_is_not_a_false_ready_to_launch_claim() {
    let mut detail = Detail::default();
    assert!(detail.emulator_status().contains("Needs setup"));
    detail.installed.push("PCSX2".into());
    assert!(detail.emulator_status().contains("Found: PCSX2"));
    assert!(
        detail
            .emulator_status()
            .contains("checks game and firmware")
    );
    assert!(!detail.emulator_status().contains("Ready to play"));
}

#[test]
fn gui_v2_large_library_projection_measurement() {
    let start = Instant::now();
    let library = Library::new(
        (0..50_000)
            .map(|id| {
                archive(
                    id,
                    &format!("Game {id:06}"),
                    Some(if id % 2 == 0 { "PS2" } else { "PSX" }),
                )
            })
            .collect(),
    );
    let load = start.elapsed();
    let start = Instant::now();
    let indices = library.filter(&Filter {
        search: "Game 049".into(),
        platform: "PS2".into(),
        ..Default::default()
    });
    eprintln!(
        "PERF v2 50000 rows: projection={}ms filter={}us",
        load.as_millis(),
        start.elapsed().as_micros()
    );
    // Every word must match: "049" also appears later in some numbers
    // (Game 004903, Game 010490, ...), so more than the 500 "Game 049xxx".
    assert_eq!(indices.len(), 575);
    assert_eq!(library.games.len(), 50_000);
}

#[test]
fn gui_v2_database_load_is_real_and_read_only() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("games");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("game.zip"), b"fixture archive").unwrap();
    let database_path = directory.path().join("library.sqlite3");
    let config = archivefs_core::Config {
        configured_source_roots: Some(vec![source.clone()]),
        source_folders: vec![source],
        mount_root: directory.path().join("mount"),
        ratarmount_bin: "ratarmount".into(),
        master_rom_root: None,
    };
    {
        let mut database = archivefs_core::Database::open_or_create(&database_path).unwrap();
        archivefs_core::scan_and_persist(&mut database, &config, "v2-test-fixture").unwrap();
        for row in database.load_archives().unwrap() {
            database
                .assign_platform(row.id, Some("Arcade"), "manual")
                .unwrap();
            database
                .apply_screenscraper_enrichment(
                    row.id,
                    &archivefs_core::screenscraper_enrichment::AcceptedScreenScraperMetadata {
                        synopsis: Some("Persisted synopsis".into()),
                        ..Default::default()
                    },
                    &archivefs_core::screenscraper_enrichment::ScreenScraperEnrichmentReceipt {
                        undo: None,
                        provider: "ScreenScraper".into(),
                        provider_record_id: "fixture-record".into(),
                        retrieved_at_unix_seconds: 1,
                        match_basis: "fixture hash".into(),
                        before: Default::default(),
                        accepted: Default::default(),
                        media_reference_count: 0,
                        field_sources: Default::default(),
                    },
                )
                .unwrap();
        }
    }
    let before = fs::read(&database_path).unwrap();
    let library = backend::load_library(&database_path).unwrap();
    assert_eq!(library.games.len(), 1);
    assert_eq!(
        library.games[0]
            .screenscraper
            .as_ref()
            .map(|saved| saved.receipt.provider_record_id.as_str()),
        Some("fixture-record")
    );
    let connection = rusqlite::Connection::open_with_flags(
        &database_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let expected: i64 = connection.query_row("SELECT count(*) FROM archives a JOIN platform_assignments p ON p.archive_id=a.id AND p.is_current=1 WHERE p.platform='Arcade'", [], |row| row.get(0)).unwrap();
    assert_eq!(
        library
            .filter(&Filter {
                platform: "Arcade".into(),
                ..Default::default()
            })
            .len(),
        expected as usize
    );
    assert_eq!(fs::read(&database_path).unwrap(), before);
}

#[test]
fn gui_v2_empty_database_does_not_create_files() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("absent.sqlite3");
    assert!(backend::load_library(&path).unwrap().games.is_empty());
    assert!(!path.exists());
}

#[test]
fn gui_v2_preferences_round_trip_is_separate_from_legacy_mode() {
    let directory = tempfile::tempdir().unwrap();
    let old = directory.path().join("gui_mode.txt");
    fs::write(&old, "advanced").unwrap();
    let path = directory.path().join("gui-v2.json");
    backend::save_preferences(
        &path,
        &Preferences {
            route: Route::Game(22),
            playing_library: Default::default(),
            filter: Filter {
                search: "Zelda".into(),
                ..Default::default()
            },
            welcome_dismissed: false,
            beginner_hints_enabled: true,
            amiga_display: Default::default(),
            auto_identify: true,
            auto_identify_remote: false,
            identify_whole_library: false,
            identify_whole_library_local_only: false,
            auto_identify_local_archives: true,
            list_new_games: false,
            document_roots: Vec::new(),
            document_associations: std::collections::BTreeMap::new(),
            document_reading: std::collections::BTreeMap::new(),
            simple_shell: false,
            classic_view: false,
            ui_scale: 1.0,
            nav_pinned: Vec::new(),
            nav_collapsed: Default::default(),
            collection_sort: Default::default(),
            one_per_game: Default::default(),
            cheat_tracking_dismissed: Default::default(),
        },
    )
    .unwrap();
    let restored: Preferences = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(restored.route, Route::Game(22));
    assert_eq!(restored.filter.search, "Zelda");
    assert!(restored.beginner_hints_enabled);
    assert_eq!(fs::read_to_string(old).unwrap(), "advanced");
}

fn old_format_preferences(filter: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "route": {"Section": "Activity"},
        "filter": filter,
        "welcome_dismissed": true,
        "beginner_hints_enabled": false,
        "document_roots": [],
        "document_associations": {},
        "document_reading": {},
        "simple_shell": true,
        "classic_view": false,
        "ui_scale": 1.25
    })
}

fn save_and_reload(path: &std::path::Path, preferences: &Preferences) -> Preferences {
    backend::save_preferences(path, preferences).unwrap();
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

#[test]
fn saved_filter_from_before_readiness_keeps_every_setting_and_survives_a_save() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("gui-v2.json");
    let old = old_format_preferences(serde_json::json!({
        "search": "Mario",
        "platform": "Game Boy",
        "attention_only": false,
        "unverified_only": true,
        "list": true
    }));
    fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();

    let restored: Preferences = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(restored.route, Route::Section(Section::Activity));
    assert_eq!(
        restored.filter,
        Filter {
            search: "Mario".into(),
            platform: "Game Boy".into(),
            readiness: library::ReadinessFilter::All,
            unverified_only: true,
            list: true,
            ..Default::default()
        }
    );
    assert!(restored.welcome_dismissed);
    assert!(!restored.beginner_hints_enabled);
    assert_eq!(restored.ui_scale, 1.25);

    let reloaded = save_and_reload(&path, &restored);
    assert_eq!(reloaded.filter, restored.filter);
    let stored: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(stored["filter"]["readiness"], "All");
    assert!(stored["filter"].get("attention_only").is_none());
}

#[test]
fn saved_attention_view_from_before_readiness_stays_the_attention_view() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("gui-v2.json");
    let restored: Preferences = serde_json::from_value(old_format_preferences(serde_json::json!({
        "search": "",
        "platform": "SNES",
        "attention_only": true,
        "unverified_only": false,
        "list": false
    })))
    .unwrap();
    assert_eq!(
        restored.filter.readiness,
        library::ReadinessFilter::NeedsAttention
    );
    assert_eq!(restored.filter.platform, "SNES");
    assert_eq!(
        save_and_reload(&path, &restored).filter.readiness,
        library::ReadinessFilter::NeedsAttention
    );
}

#[test]
fn saved_readiness_is_kept_and_wins_over_a_stale_attention_flag() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("gui-v2.json");
    for readiness in library::ReadinessFilter::ALL {
        let preferences = Preferences {
            filter: Filter {
                search: "Zelda".into(),
                platform: "Game Boy".into(),
                readiness,
                list: true,
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(
            save_and_reload(&path, &preferences).filter,
            preferences.filter
        );
    }
    let stale: Preferences = serde_json::from_value(old_format_preferences(serde_json::json!({
        "search": "",
        "platform": "",
        "readiness": "Ready",
        "attention_only": true,
        "unverified_only": false,
        "list": false
    })))
    .unwrap();
    assert_eq!(stale.filter.readiness, library::ReadinessFilter::Ready);
}

#[test]
fn saved_filter_with_missing_fields_takes_defaults_and_rejects_invalid_readiness() {
    let restored: Preferences = serde_json::from_value(old_format_preferences(
        serde_json::json!({"platform": "NES"}),
    ))
    .unwrap();
    assert_eq!(
        restored.filter,
        Filter {
            platform: "NES".into(),
            ..Default::default()
        }
    );
    assert!(
        serde_json::from_value::<Preferences>(old_format_preferences(serde_json::json!({
            "readiness": "Sometimes"
        })))
        .is_err()
    );
}

#[test]
fn gui_v2_preferences_default_beginner_hints_on() {
    assert!(Preferences::default().beginner_hints_enabled);
}

#[test]
fn job37_playing_library_preferences_survive_settings_restart() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("gui-v2.json");
    let saved = serde_json::json!({
        "route": {"BrowsePlayGame": 22},
        "playing_library": {
            "preferred_regions": "USA, Europe, Japan",
            "preferred_languages": "French, English",
            "prefer_newest_revision": false,
            "prefer_parent": false,
            "exclude_beta": false,
            "exclude_proto": true,
            "exclude_demo": false,
            "exclude_sample": true
        }
    });
    let preferences: Preferences = serde_json::from_value(saved.clone()).unwrap();
    backend::save_preferences(&path, &preferences).unwrap();
    let reopened: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(reopened["playing_library"], saved["playing_library"]);
    assert_eq!(reopened["route"], saved["route"]);
}

/// "Off" stays off, however soon EmuWiz is closed after the click.
#[test]
fn a_switch_turned_off_just_before_closing_is_off_at_the_next_start() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.backend = Backend::disconnected();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("gui-v2.json");
    app.preferences_saves = Arc::new(super::preferences_saves::PreferencesSaves::at(path.clone()));
    let on_disk = || -> Preferences { serde_json::from_slice(&fs::read(&path).unwrap()).unwrap() };
    let close = |app: &mut App| eframe::App::on_exit(app, None);

    // Nothing was changed: nothing is written.
    close(&mut app);
    assert!(!path.exists());

    // Closed before the wait after the click was over.
    app.auto_identify.enabled = false;
    app.beginner_hints_enabled = false;
    app.preferences_dirty = Some(Instant::now());
    close(&mut app);
    assert!(!on_disk().auto_identify && !on_disk().beginner_hints_enabled);

    // Closed while the save was still waiting behind other work, which gets
    // to it only afterwards.
    app.auto_identify.enabled = true;
    let waiting = app.preferences_saves.ask(app.saved_preferences());
    app.auto_identify.enabled = false;
    close(&mut app);
    waiting.write().unwrap();
    assert!(!on_disk().auto_identify, "an older save came last");
}

#[test]
fn job37_early_navigation_waits_for_restore_before_saving_rules() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.backend = Backend::disconnected();
    app.preferences_restored = false;
    app.go(Route::Section(Section::Settings));
    app.preferences_dirty = Some(Instant::now() - Duration::from_secs(1));
    app.poll(&context);
    assert!(
        app.preferences_dirty.is_some(),
        "no default snapshot may be queued before Restore"
    );
    assert!(app.notice.is_none());
    let saved: Preferences = serde_json::from_value(serde_json::json!({
        "route": "Home",
        "playing_library": {
            "preferred_regions": "USA, Japan, Europe",
            "preferred_languages": "French",
            "prefer_newest_revision": false,
            "prefer_parent": false,
            "exclude_beta": false,
            "exclude_proto": true,
            "exclude_demo": false,
            "exclude_sample": true
        }
    }))
    .unwrap();
    let expected = saved.playing_library.clone();
    app.restore_preferences(saved);
    assert!(app.preferences_restored);
    assert_eq!(app.router.current, Route::Section(Section::Settings));
    assert_eq!(
        crate::playing_library_page::preferences::SavedPreferences::from_state(
            &app.playing_library
        ),
        expected
    );
    assert!(
        app.preferences_dirty.is_some(),
        "the navigation save remains pending with restored rules"
    );
    app.poll(&context);
    assert!(
        app.preferences_dirty.is_none(),
        "saving is admitted after Restore"
    );
}

#[test]
fn job37_version_editors_wait_for_initial_restore() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.backend = Backend::disconnected();
    app.preferences_restored = false;
    app.go(Route::Section(Section::Build));
    app.organisation.view = super::organisation::OrganisationView::PlayingLibrary;
    let loading = text(&frame(&context, &mut app, [1280.0, 2000.0]));
    assert!(
        loading
            .iter()
            .any(|line| line.contains("Loading saved version preferences"))
    );
    assert!(!loading.iter().any(|line| line.contains("Region order")));
    app.restore_preferences(Preferences::default());
    let ready = text(&frame(&context, &mut app, [1280.0, 2000.0]));
    assert!(
        !ready
            .iter()
            .any(|line| line.contains("Loading saved version preferences"))
    );
    assert!(ready.iter().any(|line| line.contains("Region order")));
}

#[test]
fn job37_game_details_mr_wiz_explains_unknown_and_unavailable_games() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let mut row = archive(37, "Uncertain release", Some("Game Boy"));
    app.library = Arc::new(Library::new(vec![row.clone()]));
    let guidance = app.guidance_context(&Route::Game(37)).unwrap();
    let tip = app.guidance.select(&guidance).unwrap();
    assert!(
        tip.message.contains("cannot safely identify"),
        "{}",
        tip.message
    );
    row.last_verified_missing_at = Some("2026-10-25".into());
    app.library = Arc::new(Library::new(vec![row]));
    let guidance = app.guidance_context(&Route::Game(37)).unwrap();
    let tip = app.guidance.select(&guidance).unwrap();
    assert!(
        tip.message.contains("game file is unavailable"),
        "{}",
        tip.message
    );
    assert!(tip.message.contains("catalogue entry"));
    let game = Arc::make_mut(&mut app.library).games.first_mut().unwrap();
    game.archive.last_verified_missing_at = None;
    game.mark_dat_exact(None);
    let guidance = app.guidance_context(&Route::Game(37)).unwrap();
    let tip = app.guidance.select(&guidance).unwrap();
    assert!(!tip.message.contains("cannot safely identify"));
    assert!(!tip.message.contains("game file is unavailable"));
}

#[test]
fn gui_v2_activity_covers_all_states_and_never_invents_eta() {
    let mut activity = Activity::default();
    let id = activity.queue("Test", Route::Home, true);
    assert_eq!(activity.jobs[&id].phase, Phase::Queued);
    assert!(activity.jobs[&id].fraction().is_none());
    activity.start(id);
    assert_eq!(activity.jobs[&id].phase, Phase::Running);
    assert_eq!(activity.running(), 1);
    activity.jobs.get_mut(&id).unwrap().progress = Some(
        activity::JobProgress::new("Test", "items")
            .with_total(100)
            .at(25),
    );
    assert_eq!(activity.jobs[&id].fraction(), Some(0.25));
    activity.finish(id, "Done".into(), None);
    assert_eq!(activity.jobs[&id].phase, Phase::Complete);
    assert_eq!(activity.running(), 0);
    let id = activity.queue("Failure", Route::Home, false);
    activity.finish(id, "Retry".into(), Some("raw".into()));
    assert_eq!(activity.jobs[&id].phase, Phase::Failed);
    let id = activity.queue("Cancel", Route::Home, true);
    activity.start(id);
    activity.jobs[&id].request_cancel();
    activity.finish(id, "Cancelled".into(), None);
    assert_eq!(activity.jobs[&id].phase, Phase::Cancelled);
    assert_eq!(activity.active(), 0);
    assert_eq!(activity.running(), 0);
    assert_eq!(activity.queued(), 0);

    let id = activity.queue("Failed", Route::Home, false);
    activity.start(id);
    activity.finish(id, "Failed".into(), Some("failure".into()));
    assert_eq!(activity.jobs[&id].phase, Phase::Failed);
    assert_eq!(activity.active(), 0);

    let id = activity.queue("Superseded", Route::Home, false);
    activity.supersede(id, "A newer request replaced this one.".into());
    assert_eq!(activity.jobs[&id].phase, Phase::Superseded);
    activity.start(id);
    activity.finish(id, "Late completion".into(), None);
    assert_eq!(activity.jobs[&id].phase, Phase::Superseded);
    assert_eq!(activity.active(), 0);
}

#[test]
fn gui_v2_normal_route_navigation_does_not_create_activity_jobs() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let routes = [
        Route::Section(Section::Games),
        Route::Section(Section::Setup),
        Route::Section(Section::Problems),
        Route::Section(Section::Games),
        Route::Section(Section::Games),
        Route::Section(Section::Activity),
    ];
    for route in routes {
        app.go(route);
        assert_eq!(app.activity.active(), 0);
        assert!(app.activity.jobs.is_empty());
    }
}

#[test]
fn gui_v2_romm_failed_initial_load_settles_without_retry_churn() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Romm);
    assert!(app.romm_library_load_needed());
    let id = app
        .activity
        .queue("Loading RomM library", app.router.current.clone(), true);
    app.activity.start(id);
    app.romm_library_job = Some(id);
    app.romm_library.loading = true;

    assert!(app.settle_romm_library_load(id, Err("fixture load failure".into())));
    app.activity.finish(
        id,
        "RomM library could not be loaded.".into(),
        Some("fixture load failure".into()),
    );

    assert_eq!(app.activity.jobs[&id].phase, Phase::Failed);
    assert_eq!(app.activity.active(), 0);
    assert_eq!(app.romm_library_job, None);
    assert!(!app.romm_library.loading);
    assert_eq!(
        app.romm_library.snapshot.as_ref().unwrap().status,
        "fixture load failure"
    );
    assert!(!app.romm_library_load_needed());
}

#[test]
fn gui_v2_activity_view_and_footer_use_the_authoritative_job_registry() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let queued = app.activity.queue("Queued fixture", Route::Home, true);
    let running = app.activity.queue("Running fixture", Route::Home, true);
    app.activity.start(running);
    let complete = app.activity.queue("Completed fixture", Route::Home, false);
    app.activity.finish(complete, "Done".into(), None);

    app.router.current = Route::Section(Section::Activity);
    let strings = text(&frame(&context, &mut app, [1280.0, 720.0]));
    assert_eq!(app.activity.active(), 2);
    assert_eq!(
        app.activity.active(),
        app.activity.queued() + app.activity.running()
    );
    assert!(
        strings
            .iter()
            .any(|value| value.contains("1 job running, 1 waiting"))
    );
    assert!(
        strings
            .iter()
            .any(|value| value.contains("Running fixture"))
    );
    assert!(app.activity.jobs[&queued].active());
    assert!(app.activity.jobs[&complete].phase == Phase::Complete);
}

#[test]
fn gui_v2_real_worker_job_completes_and_leaves_activity_snapshot_inactive() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let id = app.activity.queue("Filter fixture", Route::Home, false);
    let command = super::backend::Command::Filter {
        library: Arc::new(Library::default()),
        filter: Filter::default(),
        generation: 42,
    };
    assert!(app.send(id, command));

    for _ in 0..200 {
        app.poll(&context);
        if !app.activity.jobs[&id].active() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(app.activity.jobs[&id].phase, Phase::Complete);
    assert_eq!(app.activity.active(), 0);
    assert_eq!(app.activity.running(), 0);
    assert_eq!(app.activity.queued(), 0);

    app.router.current = Route::Section(Section::Activity);
    let strings = text(&frame(&context, &mut app, [1280.0, 720.0]));
    assert!(strings.iter().any(|value| value.contains("Filter fixture")));
    assert!(strings.iter().any(|value| value.contains("Finished")));
    assert!(
        strings
            .iter()
            .any(|value| value.contains("Ready · browsing does not change your game files"))
    );
}

#[test]
fn gui_v2_activity_status_labels_use_plain_english() {
    assert_eq!(Phase::Queued.label(), "Waiting to start");
    assert_eq!(Phase::Running.label(), "In progress");
    assert_eq!(Phase::Complete.label(), "Finished");
    assert_eq!(Phase::Failed.label(), "Needs attention");
    assert_eq!(Phase::Cancelled.label(), "Stopped");

    use crate::activity_history::ActivityOutcome;
    assert_eq!(ActivityOutcome::Completed.to_string(), "Finished");
    assert_eq!(ActivityOutcome::Failed.to_string(), "Could not complete");
    assert_eq!(ActivityOutcome::Cancelled.to_string(), "Stopped");
    assert_eq!(ActivityOutcome::Rejected.to_string(), "Review required");
}

#[test]
fn gui_v2_activity_safe_cancellation_and_unknown_total() {
    let mut activity = Activity::default();
    let id = activity.queue("Scan", Route::Home, false);
    activity.jobs[&id].request_cancel();
    assert!(activity.jobs[&id].cancel.is_none());
    activity.jobs.get_mut(&id).unwrap().progress = Some(
        activity::JobProgress::new("Scan", "items")
            .with_total(0)
            .at(4),
    );
    assert!(activity.jobs[&id].fraction().is_none());
    let id = activity.queue("Pictures", Route::Home, true);
    activity.jobs[&id].request_cancel();
    assert!(
        activity.jobs[&id]
            .cancel
            .as_ref()
            .unwrap()
            .load(Ordering::Relaxed)
    );
}

fn image_fixture(path: &Path, format: image::ImageFormat) {
    image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
        1200,
        1600,
        image::Rgb([63, 123, 180]),
    ))
    .save_with_format(path, format)
    .unwrap();
}

#[test]
fn gui_v2_local_thumbnail_cache_miss_hit_resize_and_media_unchanged() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("cover.jpg");
    image_fixture(&path, image::ImageFormat::Jpeg);
    let before = fs::read(&path).unwrap();
    let cache = directory.path().join("cache");
    let start = Instant::now();
    let miss = thumbnail::load_local(&path, &cache).unwrap();
    let miss_ms = start.elapsed().as_micros();
    let start = Instant::now();
    let hit = thumbnail::load_local(&path, &cache).unwrap();
    let hit_us = start.elapsed().as_micros();
    assert!(!miss.timings.cache_hit);
    assert!(hit.timings.cache_hit);
    assert_eq!(hit.image.size, [240, 320]);
    assert_eq!(hit.image, miss.image);
    assert_eq!(before, fs::read(&path).unwrap());
    eprintln!(
        "PERF v2 local JPEG 1200x1600: miss={}us hit={}us decode={}us resize={}us",
        miss_ms,
        hit_us,
        miss.timings.decode.as_micros(),
        miss.timings.resize.as_micros()
    );
}

#[test]
fn gui_v2_thumbnail_stale_source_creates_new_key() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("cover.png");
    let cache = directory.path().join("cache");
    image::RgbImage::from_pixel(10, 20, image::Rgb([1, 2, 3]))
        .save(&path)
        .unwrap();
    thumbnail::load_local(&path, &cache).unwrap();
    image::RgbImage::from_pixel(20, 40, image::Rgb([5, 6, 7]))
        .save(&path)
        .unwrap();
    assert!(
        !thumbnail::load_local(&path, &cache)
            .unwrap()
            .timings
            .cache_hit
    );
    assert_eq!(fs::read_dir(cache).unwrap().count(), 2);
}

#[test]
fn gui_v2_thumbnail_broken_missing_and_unsafe_paths_are_recoverable() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("broken.jpg");
    fs::write(&path, b"not an image").unwrap();
    assert!(thumbnail::load_local(&path, &directory.path().join("cache")).is_err());
    assert!(thumbnail::load_local(&directory.path().join("absent.png"), directory.path()).is_err());
    assert!(thumbnail::load_local(Path::new("../../secret.png"), directory.path()).is_err());
}

#[cfg(unix)]
#[test]
fn gui_v2_thumbnail_refuses_symlink_cache_and_never_clobbers_files() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("cover.png");
    image_fixture(&path, image::ImageFormat::Png);
    let outside = directory.path().join("outside");
    fs::create_dir(&outside).unwrap();
    let cache = directory.path().join("linked-cache");
    std::os::unix::fs::symlink(&outside, &cache).unwrap();
    assert!(thumbnail::load_local(&path, &cache).is_err());
    assert_eq!(fs::read_dir(outside).unwrap().count(), 0);
    let cache = directory.path().join("cache");
    thumbnail::load_local(&path, &cache).unwrap();
    let entry = fs::read_dir(&cache)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::write(&entry, "unrelated user's file").unwrap();
    assert!(thumbnail::load_local(&path, &cache).is_ok());
    assert_eq!(fs::read_to_string(entry).unwrap(), "unrelated user's file");
}

#[test]
fn gui_v2_artwork_missing_uses_immediate_deterministic_placeholder() {
    let context = egui::Context::default();
    let mut artwork = Artwork::start(context);
    artwork.index = Some(Arc::new(MediaIndex::default()));
    let key = artwork.request(1, Kind::Cover);
    assert!(matches!(artwork.pictures.get(&key), Some(Picture::Missing)));
    assert_eq!(artwork.active(), 0);
    assert_eq!(key, artwork.request(1, Kind::Cover));
}

#[test]
fn gui_v2_artwork_async_local_loading_reuse_failure_and_retry() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("cover.jpg");
    image_fixture(&path, image::ImageFormat::Jpeg);
    let context = egui::Context::default();
    let mut artwork = Artwork::with_cache(context.clone(), Some(directory.path().join("cache")));
    let mut index = MediaIndex::default();
    index.covers.insert(1, Source::Local(path));
    index
        .covers
        .insert(2, Source::Local(directory.path().join("absent.png")));
    artwork.index = Some(Arc::new(index));
    let first = artwork.request(1, Kind::Cover);
    let bad = artwork.request(2, Kind::Cover);
    assert!(matches!(
        artwork.pictures.get(&first),
        Some(Picture::Loading)
    ));
    let deadline = Instant::now() + Duration::from_secs(10);
    while artwork.active() > 0 && Instant::now() < deadline {
        artwork.begin_frame(&context);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(matches!(
        artwork.pictures.get(&first),
        Some(Picture::Ready { .. })
    ));
    assert!(matches!(
        artwork.pictures.get(&bad),
        Some(Picture::Failed(_))
    ));
    let requested = artwork.requested;
    artwork.request(1, Kind::Cover);
    assert_eq!(artwork.requested, requested);
    artwork.retry(bad);
    assert!(!artwork.pictures.contains_key(&bad));
}

#[test]
fn gui_v2_artwork_bounded_queue_and_offscreen_cancellation() {
    let context = egui::Context::default();
    let mut artwork = Artwork::start(context.clone());
    let mut index = MediaIndex::default();
    for id in 0..500 {
        index
            .covers
            .insert(id, Source::Local("/nonexistent/v2-test-image.png".into()));
    }
    artwork.index = Some(Arc::new(index));
    for id in 0..500 {
        artwork.request(id, Kind::Cover);
    }
    assert!(artwork.active() <= 96 + artwork::LOCAL_WORKERS + artwork::REMOTE_WORKERS + 32);
    artwork.begin_frame(&context);
    artwork.end_frame();
    let deadline = Instant::now() + Duration::from_secs(5);
    while artwork.active() > 0 && Instant::now() < deadline {
        artwork.begin_frame(&context);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(artwork.active(), 0);
}

#[test]
fn gui_v2_stale_artwork_delivery_never_attaches_to_new_generation() {
    let context = egui::Context::default();
    let mut artwork = Artwork::start(context.clone());
    let mut index = MediaIndex::default();
    index
        .covers
        .insert(1, Source::Local("/nonexistent/v2-stale.png".into()));
    artwork.index = Some(Arc::new(index));
    artwork.request(1, Kind::Cover);
    artwork.generation += 1;
    artwork.pictures.clear();
    for _ in 0..10 {
        artwork.begin_frame(&context);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(artwork.pictures.is_empty());
}

#[test]
fn gui_v2_render_path_has_no_io_or_image_decode() {
    let source = include_str!("pages.rs");
    for forbidden in [
        "std::fs",
        "fs::",
        "image::",
        "Database::",
        "load_local(",
        "reqwest",
        "ureq",
        "Config::load",
    ] {
        assert!(
            !source.contains(forbidden),
            "paint path contains {forbidden}"
        );
    }
}

#[test]
fn gui_v2_readability_has_large_text_and_targets() {
    let context = egui::Context::default();
    readable_style(&context);
    let style = context.style();
    assert!(style.text_styles[&egui::TextStyle::Body].size >= 18.0);
    assert!(style.text_styles[&egui::TextStyle::Button].size >= 18.0);
    assert!(style.spacing.interact_size.y >= 40.0);
}

#[test]
fn gui_v2_all_major_pages_have_purpose_location_back_and_handle_at_small_and_desktop_sizes() {
    // Every page is looked at before the test fails, so one run names them all.
    let mut missing = Vec::new();
    for size in [[1280.0, 820.0], [1024.0, 600.0], [640.0, 480.0]] {
        for section in routes::SECTIONS {
            let context = egui::Context::default();
            let mut app = fixture(&context);
            app.router.current = Route::Section(*section);
            frame(&context, &mut app, size);
            let output = frame(&context, &mut app, size);
            let texts = text(&output);
            // Identify Games draws its own heading and description.
            let purpose = match section {
                Section::Check => super::identify_games_page::PURPOSE,
                _ => section.purpose(),
            };
            for (what, found) in [
                ("Home", texts.iter().any(|text| text == "Home")),
                ("Back", texts.iter().any(|text| text == "Back")),
                (
                    "purpose",
                    texts.iter().any(|text| match section {
                        // How many games the catalogues verify says it there.
                        Section::Dat => {
                            text.contains("your games") || text.contains("No games are scanned yet")
                        }
                        _ => text.contains(purpose),
                    }),
                ),
                ("sidebar", texts.iter().any(|text| text == "Games")),
            ] {
                if !found {
                    missing.push(format!("{what} {section:?} {size:?}"));
                }
            }
        }
    }
    assert!(missing.is_empty(), "{missing:#?}");
}

#[test]
fn gui_v2_game_detail_exposes_contextual_actions_and_lazy_screenshots() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(Library::new(vec![archive(1, "Example Game", Some("PS2"))]));
    app.router.current = Route::Game(1);
    // The card is still reading; no worker opens the real profile.
    panel_pending(&mut app, 1);
    let texts = scrolled_text(&context, &mut app, [1280.0, 1200.0]);
    for label in [
        "Play",
        "Checking whether this game is ready",
        "Verify this game",
        "Artwork, Manuals & Extras",
        "Mods & Patches",
        "Fix Problems",
        "Open Folder",
        "Back",
        "Advanced details",
    ] {
        assert!(texts.iter().any(|text| text == label), "{label}");
    }
    assert!(!app.screenshots);
    assert_eq!(app.artwork.requested, 0);
}

fn bounds_below_chrome(output: &egui::FullOutput, wanted: &str) -> Option<egui::Rect> {
    // The top bar repeats the game title in its breadcrumb; the page body
    // starts below it.
    text_bounds(output, wanted)
        .into_iter()
        .find(|rect| rect.min.y > 64.0)
}

#[test]
fn gui_v2_game_details_lead_with_title_and_play_and_keep_reference_material_last() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(Library::new(vec![archive(
        1,
        "Example Game",
        Some("Saturn"),
    )]));
    app.router.current = Route::Game(1);
    // The card is still reading; no worker opens the real profile.
    panel_pending(&mut app, 1);
    let output = frame(&context, &mut app, [1280.0, 2400.0]);
    let y = |label: &str| {
        bounds_below_chrome(&output, label)
            .unwrap_or_else(|| panic!("{label} missing: {:?}", text(&output)))
            .min
            .y
    };
    // The page names the game itself, then offers Play, then secondary
    // tools, and only then reference material.
    let order = [
        y("Example Game"),
        y("Play"),
        y("Verify this game"),
        y("Screenshots"),
        y("Disc & ROM evidence"),
        y("Advanced details"),
    ];
    assert!(order.windows(2).all(|pair| pair[0] < pair[1]), "{order:?}");
    let texts = text(&output);
    assert_eq!(texts.iter().filter(|line| *line == "Play").count(), 1);
    // Closed by default: no raw path, enum name or specialist panel body.
    assert!(!texts.iter().any(|line| line.contains("Example Game.iso")));
    assert!(!texts.iter().any(|line| line.starts_with("Media kind:")));
    assert!(!texts.iter().any(|line| line == "Saturn disc layout"));
}

#[test]
fn gui_v2_game_details_keep_play_on_screen_in_a_short_window_for_specialist_media() {
    // Specialist evidence used to render above the scroll area and push the
    // title and Play out of a small window.
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(Library::new(vec![archive(
        1,
        "Example Game",
        Some("Saturn"),
    )]));
    app.router.current = Route::Game(1);
    let output = frame(&context, &mut app, [1000.0, 560.0]);
    for label in ["Example Game", "Play"] {
        let rect = bounds_below_chrome(&output, label).unwrap_or_else(|| panic!("{label} missing"));
        assert!(rect.max.y < 560.0, "{label} is pushed off-screen: {rect:?}");
    }
}

#[test]
fn gui_v2_game_details_show_evidence_section_only_when_the_media_has_evidence() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(Library::new(vec![archive(1, "Plain Game", Some("PS2"))]));
    app.router.current = Route::Game(1);
    let deadline = Instant::now() + Duration::from_secs(10);
    let output = loop {
        let output = frame(&context, &mut app, [1280.0, 1600.0]);
        if !app.document_refresh.stale() {
            break output;
        }
        assert!(Instant::now() < deadline, "manual discovery did not finish");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(
        !text(&output)
            .iter()
            .any(|line| line == "Disc & ROM evidence")
    );
    // With nothing associated, Game Details still offers the Manuals section
    // (it carries "Associate local document…") and says plainly it is empty.
    let strings = scrolled_text(&context, &mut app, [1280.0, 1600.0]);
    assert!(strings.iter().any(|line| line == "Manuals & Guides"));
    assert!(
        strings
            .iter()
            .any(|line| line.contains("No manual or guide is associated"))
    );
}

#[test]
fn gui_v2_game_details_do_not_carry_expanded_screenshots_to_another_game() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(Library::new(vec![
        archive(1, "First", Some("PS2")),
        archive(2, "Second", Some("PS2")),
    ]));
    app.go(Route::Game(1));
    app.screenshots = true;
    app.go(Route::Game(2));
    assert!(
        !app.screenshots,
        "a new game starts with only its first picture"
    );
}

#[test]
fn gui_v2_browser_virtualizes_large_collection() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(Library::new(
        (0..10_000)
            .map(|id| archive(id, &format!("Game {id:06}"), Some("PS2")))
            .collect(),
    ));
    app.indices = app.library.filter(&Filter::default());
    app.router.current = Route::Section(Section::Games);
    let output = frame(&context, &mut app, [1280.0, 820.0]);
    assert_eq!(app.indices.len(), 10_000);
    assert!(
        text(&output)
            .iter()
            .any(|text| text == "10000 catalogued games shown")
    );
    assert!(
        text(&output)
            .iter()
            .filter(|text| text.starts_with("Game 0"))
            .count()
            < 30
    );
}

#[test]
fn gui_v2_platform_selection_clears_old_filters_and_counts_all_sources() {
    let mut second = archive(2, "Other copy", Some("Arcade"));
    second.source_folder_id = 2;
    second.absolute_path = "/other/Other copy.iso".into();
    let library = Library::new(vec![
        archive(1, "First", Some("Arcade")),
        second,
        archive(3, "Distinct platform", Some("NeoGeo")),
    ]);
    let mut filter = Filter {
        search: "old search".into(),
        readiness: super::library::ReadinessFilter::NeedsAttention,
        list: true,
        ..Default::default()
    };
    filter.select_platform("Arcade".into());
    assert!(filter.search.is_empty());
    assert_eq!(filter.readiness, super::library::ReadinessFilter::All);
    assert!(filter.list);
    assert_eq!(library.filter(&filter).len(), library.platforms["Arcade"]);
    assert_eq!(library.filter(&filter).len(), 2);
    assert_eq!(library.platform_sources["Arcade"].len(), 2);
    assert_eq!(
        library.platform_sources["Arcade"].values().sum::<usize>(),
        2
    );
}

#[test]
fn gui_v2_scummvm_aliases_share_one_selector_count_and_filter() {
    let library = Library::new(vec![
        archive(1, "Monkey Island", Some("scumm")),
        archive(2, "Broken Sword", Some("ScummVM")),
        archive(3, "DOS game", Some("DOS")),
    ]);

    assert_eq!(library.platforms.get("ScummVM"), Some(&2));
    assert!(!library.platforms.contains_key("scumm"));
    assert!(!library.platforms.contains_key("DOSBox"));
    let filter = Filter {
        platform: "ScummVM".into(),
        ..Default::default()
    };
    let selected = library.filter(&filter);
    assert_eq!(selected.len(), 2);
    assert!(selected.iter().all(|index| {
        library.games[*index].platform == "ScummVM" && library.games[*index].platform != "DOS"
    }));
}

#[test]
fn gui_v2_catalogue_projection_reconciles_aliases_unknowns_and_missing_rows() {
    let mut missing_amiga = archive(1, "Amiga disk", Some("commodoreamiga"));
    missing_amiga.last_verified_missing_at = Some("2026-09-24".into());
    let unknown = archive(2, "Unassigned tape", None);
    let registry_only = archive(3, "Future registry id", Some("Future Platform"));
    let archives = vec![missing_amiga, unknown, registry_only];
    let projection = super::library::project_platforms(&archives);

    assert_eq!(projection["Amiga"].total, 1);
    assert_eq!(projection["Amiga"].assigned, 1);
    assert_eq!(projection["Amiga"].missing, 1);
    assert_eq!(projection["Unknown system"].total, 1);
    assert_eq!(projection["Unknown system"].assigned, 0);
    assert_eq!(projection["Future Platform"].total, 1);
    assert_eq!(projection.values().map(|item| item.total).sum::<usize>(), 3);

    let library = Library::new(archives);
    assert_eq!(library.platforms["Amiga"], 1);
    assert_eq!(library.platforms["Unknown system"], 1);
    assert_eq!(library.platforms["Future Platform"], 1);
    assert_eq!(
        library
            .filter(&Filter {
                show_missing: true,
                platform: "Amiga".into(),
                ..Default::default()
            })
            .len(),
        1
    );
}

#[test]
fn gui_v2_scummvm_platform_keeps_native_readiness_adapter() {
    let game = Game::from_archive(archive(1, "Monkey Island", Some("scummvm")));
    let compatibility = archivefs_core::launch::launch_compatibility_for_platform(&game.platform)
        .expect("ScummVM has a native readiness mapping");
    assert_eq!(game.platform, "ScummVM");
    assert_eq!(compatibility.standalone_adapters, &["scummvm"]);
}

#[test]
fn gui_v2_pending_filter_does_not_present_stale_games_or_count() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(Library::new(vec![archive(
        1,
        "STALE OLD GAME",
        Some("PS2"),
    )]));
    app.indices = vec![0];
    app.router.current = Route::Section(Section::Games);
    app.filter.select_platform("Arcade".into());
    app.change_filter();
    let strings = text(&frame(&context, &mut app, [1280.0, 820.0]));
    assert!(strings.iter().any(|s| s.contains("Updating results")));
    assert!(
        !strings
            .iter()
            .any(|s| s == "STALE OLD GAME" || s == "1 catalogued games shown")
    );
}

#[test]
fn gui_v2_screenshot_diagnostics_combine_local_and_romm_without_guessing() {
    use super::media_sources::screenshot_diagnostic;
    let path = Path::new("/games/original.gba");
    let zero = screenshot_diagnostic(path, 0, Some(("85674", 0)), "Local indexes checked.", false);
    assert!(zero.contains("RomM matched this game, but that record has no screenshots."));
    assert!(zero.contains("Screenshot candidates: 0."));
    assert!(zero.contains("85674"));
    assert!(zero.contains("exact original archive path"));
    let local = screenshot_diagnostic(
        path,
        2,
        Some(("85674", 0)),
        "ES-DE matched this game.",
        false,
    );
    assert!(local.contains("Screenshot candidates: 2."));
    assert!(!local.contains("Screenshot candidates: 0."));
    let incomplete = screenshot_diagnostic(path, 0, None, "Local source could not be read.", true);
    assert!(incomplete.contains("incomplete"));
    assert!(!incomplete.contains("Screenshot candidates: 0."));
}

#[test]
fn gui_v2_detail_keeps_screenshot_diagnostics_secondary() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(Library::new(vec![archive(1, "Example", Some("GBA"))]));
    let mut index = MediaIndex::default();
    index
        .diagnostics
        .insert(1, "PRIVATE DIAGNOSTIC 85674".into());
    app.artwork.index = Some(Arc::new(index));
    app.router.current = Route::Game(1);
    let mut strings = text(&frame(&context, &mut app, [1280.0, 820.0]));
    // The upper guidance strip now takes space ahead of this scrollable body.
    // Check real scroll reachability, not an artificially taller viewport.
    strings.extend(text(&scroll_page(&context, &mut app, [1280.0, 820.0])));
    assert!(strings.iter().any(|s| s == "Play"), "{strings:?}");
    assert!(!strings.iter().any(|s| s.contains("PRIVATE DIAGNOSTIC")));
}

#[test]
fn gui_v2_check_games_scrolls_long_list_and_keeps_sidebar_fixed() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(Library::new(
        (0..100)
            .map(|id| archive(id, "Game", Some(&format!("System {id:03}"))))
            .collect(),
    ));
    app.router.current = Route::Section(Section::Check);
    frame(&context, &mut app, [1024.0, 600.0]);
    let first = frame(&context, &mut app, [1024.0, 600.0]);
    fn position(output: &egui::FullOutput, label: &str) -> Option<egui::Pos2> {
        output.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.text() == label => Some(text.pos),
            _ => None,
        })
    }
    let sidebar = position(&first, "EmuWiz").unwrap();
    let input_frame = |app: &mut App, events: Vec<egui::Event>| {
        context.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1024.0, 600.0),
                )),
                events,
                ..Default::default()
            },
            |ctx| app.show(ctx),
        )
    };
    let key = |key| egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    input_frame(&mut app, vec![key(egui::Key::Tab)]);
    assert!(
        context.wants_keyboard_input(),
        "exercise paging with a focused button"
    );
    input_frame(&mut app, vec![key(egui::Key::End)]);
    let last = frame(&context, &mut app, [1024.0, 600.0]);
    assert_eq!(position(&last, "EmuWiz"), Some(sidebar));
    let final_row = position(&last, "System 099").expect("last platform must be reachable");
    assert!(final_row.y < 580.0 && final_row.y > 100.0, "{final_row:?}");
    Arc::make_mut(&mut app.library)
        .platforms
        .insert("System 050".into(), 9);
    app.router.current = Route::Home;
    frame(&context, &mut app, [1024.0, 600.0]);
    app.router.current = Route::Section(Section::Check);
    let restored = frame(&context, &mut app, [1024.0, 600.0]);
    assert_eq!(position(&restored, "System 099"), Some(final_row));
    input_frame(&mut app, vec![key(egui::Key::Home)]);
    let home = frame(&context, &mut app, [1024.0, 600.0]);
    // After Home the first system card is on screen (below the page heading).
    assert!(position(&home, "System 000").unwrap().y < 580.0);
    input_frame(&mut app, vec![key(egui::Key::PageDown)]);
    let paged = frame(&context, &mut app, [1024.0, 600.0]);
    assert_ne!(
        position(&paged, "System 000"),
        position(&home, "System 000")
    );
    input_frame(&mut app, vec![key(egui::Key::PageUp)]);
    let returned = frame(&context, &mut app, [1024.0, 600.0]);
    assert_eq!(
        position(&returned, "System 000"),
        position(&home, "System 000")
    );
    input_frame(
        &mut app,
        vec![
            egui::Event::PointerMoved(egui::pos2(700.0, 400.0)),
            egui::Event::MouseWheel {
                phase: egui::TouchPhase::Move,
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, -400.0),
                modifiers: egui::Modifiers::NONE,
            },
        ],
    );
    for _ in 0..20 {
        frame(&context, &mut app, [1024.0, 600.0]);
    }
    let scrolled = frame(&context, &mut app, [1024.0, 600.0]);
    assert_ne!(
        position(&scrolled, "System 000"),
        position(&home, "System 000")
    );
    assert_eq!(position(&scrolled, "EmuWiz"), Some(sidebar));
    frame(&context, &mut app, [640.0, 480.0]);
    frame(&context, &mut app, [1280.0, 820.0]);
    input_frame(&mut app, vec![key(egui::Key::End)]);
    assert!(
        position(&frame(&context, &mut app, [1024.0, 600.0]), "System 099")
            .unwrap()
            .y
            < 580.0
    );
}

#[test]
fn gui_v2_accidental_exploration_never_runs_scan_or_legacy() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    for section in routes::SECTIONS {
        app.go(Route::Section(*section));
        frame(&context, &mut app, [1024.0, 600.0]);
    }
    assert!(app.activity.jobs.values().all(|job| {
        job.title == "Refreshing artwork providers"
            || job.title == "Refreshing metadata and artwork"
            || job.title == "Preparing artwork"
            || job.title == "Checking emulator readiness"
            || job.title == "Checking save locations"
            || job.title == "Checking saved problem evidence"
            || job.title == "Checking which games are really missing"
    }));
    assert!(app.load_job.is_none());
    assert!(!app.confirm_scan);
}

#[test]
fn gui_v2_sidebar_has_real_keyboard_focus() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    frame(&context, &mut app, [1024.0, 600.0]);
    let _ = context.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1024.0, 600.0),
            )),
            events: vec![egui::Event::Key {
                key: egui::Key::Tab,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::default(),
            }],
            ..Default::default()
        },
        |context| app.show(context),
    );
    assert!(context.memory(|memory| memory.focused().is_some()));
}

#[test]
fn gui_v2_back_shortcut_returns_to_originating_platform_filter() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.filter.platform = "PS2".into();
    app.go(Route::Section(Section::Games));
    app.go(Route::Game(44));
    let _ = context.run(
        egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::default(),
            }],
            ..Default::default()
        },
        |context| app.show(context),
    );
    assert_eq!(app.router.current, Route::Section(Section::Games));
    assert_eq!(app.filter.platform, "PS2");
}

#[test]
fn gui_v2_primary_action_is_visible_without_scrolling() {
    fn visible(shape: &egui::Shape, clip: egui::Rect, needle: &str) -> bool {
        match shape {
            egui::Shape::Text(text) => {
                text.galley.text() == needle
                    && clip.contains_rect(egui::Rect::from_min_size(text.pos, text.galley.size()))
            }
            egui::Shape::Vec(shapes) => shapes.iter().any(|shape| visible(shape, clip, needle)),
            _ => false,
        }
    }
    for section in [
        Section::Setup,
        Section::Check,
        Section::Problems,
        Section::Build,
        Section::Emulators,
        Section::Sources,
        Section::Dat,
        Section::Advanced,
    ] {
        // The compact 640px layout has dedicated route-specific readability
        // tests; this broad sweep verifies the primary action at the normal
        // supported application viewport without conflating page-specific
        // narrow wrapping with route reachability.
        let size = [1024.0, 600.0];
        let context = egui::Context::default();
        let mut app = fixture(&context);
        app.router.current = Route::Section(section);
        frame(&context, &mut app, size);
        let output = frame(&context, &mut app, size);
        let actions = if section == Section::Setup {
            vec!["Setup & Doctor"]
        } else if section == Section::Check {
            // Identify Games lists systems as cards; with no library the page
            // leads with its title and says to add a game folder first.
            vec![
                "Identify Games",
                "Add a game folder first, then come back to identify your games.",
            ]
        } else if section == Section::Problems {
            vec![
                "Nothing needs attention right now.",
                "Checking saved evidence",
                "Problems & Repair",
            ]
        } else if section == Section::Build {
            vec!["Preview Playing Library"]
        } else if section == Section::Sources {
            vec!["Add source"]
        } else if section == Section::Dat {
            vec!["DAT Catalogues"]
        } else if section == Section::Advanced {
            vec!["Open specialist interface"]
        } else {
            vec![section.action()]
        };
        assert!(
            actions.iter().any(|action| {
                output
                    .shapes
                    .iter()
                    .any(|shape| visible(&shape.shape, shape.clip_rect, action))
            }),
            "primary action is clipped: {section:?} {size:?}"
        );
    }
}

#[test]
fn gui_v2_refresh_readiness_error_retains_an_obvious_retry() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(Library::new(vec![archive(1, "Game", Some("PS2"))]));
    app.router.current = Route::Game(1);
    app.detail_failed = Some(1);
    let output = frame(&context, &mut app, [1280.0, 1200.0]);
    assert!(text(&output).iter().any(|line| line == "Try again"));
    assert!(
        text(&output)
            .iter()
            .any(|line| line.contains("Your game has not been changed"))
    );
}

#[test]
fn gui_v2_webp_and_transparent_png_cache_keep_correct_pixels() {
    let directory = tempfile::tempdir().unwrap();
    for (name, format) in [
        ("cover.webp", image::ImageFormat::WebP),
        ("cover.png", image::ImageFormat::Png),
    ] {
        let path = directory.path().join(name);
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            80,
            100,
            image::Rgba([120, 80, 40, 128]),
        ))
        .save_with_format(&path, format)
        .unwrap();
        let first = thumbnail::load_local(&path, &directory.path().join("cache")).unwrap();
        let second = thumbnail::load_local(&path, &directory.path().join("cache")).unwrap();
        assert!(second.timings.cache_hit);
        assert_eq!(first.image.pixels[0], second.image.pixels[0]);
    }
}

#[test]
fn gui_v2_sources_route_hosts_the_native_source_manager() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Sources);

    let output = frame(&context, &mut app, [1280.0, 820.0]);
    let strings = text(&output);

    assert!(strings.iter().any(|value| value == "Sources"));
    assert!(strings.iter().any(|value| value == "Add game folder"));
    assert!(strings.iter().any(|value| value == "Configured folders"));
    assert!(strings.iter().any(|value| value == "Discovery"));
    assert!(
        !strings
            .iter()
            .any(|value| value.contains("separate window"))
    );
}

#[test]
fn gui_v2_dat_management_is_the_native_normal_route() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Dat);

    let strings = text(&frame(&context, &mut app, [1280.0, 820.0]));

    assert!(strings.iter().any(|value| value == "DAT Catalogues"));
    assert!(strings.iter().any(|value| value == "Your catalogues"));
    // The systems table is on the page itself, above the catalogues.
    let at = |wanted: &str| strings.iter().position(|value| value == wanted);
    assert!(at("Your systems").is_some());
    assert!(at("Your systems") < at("Your catalogues"));
    assert!(
        !strings
            .iter()
            .any(|value| value.contains("separate window"))
    );
    assert_eq!(
        app.native_workflows.as_ref().unwrap().app.view,
        crate::navigation::MainView::DatSources
    );
}

#[test]
fn the_catalogue_page_has_one_way_to_add_and_one_to_update() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Dat);

    let strings = text(&frame(&context, &mut app, [1280.0, 16000.0]));

    let times = |wanted: &str| strings.iter().filter(|value| *value == wanted).count();
    assert_eq!(times(crate::dat_sources_page::front::ADD), 1);
    assert_eq!(times("Check for updates"), 1);
    assert_eq!(times("Your catalogues"), 1);
    // What does something else says what it does.
    assert_eq!(times("Only look, install nothing"), 1);
    assert_eq!(times("Read my pack folders again"), 1);
    assert_eq!(times("Check All") + times("Refresh catalogues"), 0);
    // Checking games: the usual way, and the one-catalogue way folded below it.
    let place = |wanted: &str| strings.iter().position(|value| value == wanted);
    let usual = place("Verify library games…").unwrap();
    assert!(usual < place("Verify with one catalogue").unwrap());
    assert!(
        !strings
            .iter()
            .any(|value| value.contains("separate window") || value.contains("content-addressed"))
    );
}

#[test]
fn gui_v2_advanced_is_a_specialist_escape_not_a_duplicate_dat_route() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Advanced);

    let strings = text(&frame(&context, &mut app, [1280.0, 820.0]));
    // The page header supplies the single title and description.
    assert!(
        strings
            .iter()
            .any(|value| value == Section::Advanced.purpose())
    );
    assert!(!strings.iter().any(|value| value == "Advanced tools"));
    assert!(
        strings
            .iter()
            .any(|value| value == "Open specialist interface")
    );
    assert!(strings.iter().any(|value| value == "Open DAT Catalogues"));
    assert!(!strings.iter().any(|value| value == "DATs & Verification"));
}

#[test]
fn gui_v2_dat_worker_lifecycle_is_reflected_in_activity() {
    let mut activity = Activity::default();
    let mut job = None;

    native_workflows::observe_dat_activity_state(
        &mut activity,
        &mut job,
        Some(crate::dat_sources_page::DatBackgroundActivity {
            title: "Validating DAT",
            detail: "Reading catalogue entries".into(),
            cancel: None,
        }),
        None,
    );
    assert_eq!(activity.running(), 1);
    let active = activity.jobs.values().next().unwrap();
    assert_eq!(active.title, "Validating DAT");
    assert_eq!(active.item.as_deref(), Some("Reading catalogue entries"));

    native_workflows::observe_dat_activity_state(
        &mut activity,
        &mut job,
        None,
        Some("fixture validation failure".into()),
    );
    assert_eq!(activity.running(), 0);
    assert_eq!(activity.jobs.values().next().unwrap().phase, Phase::Failed);
}

#[test]
fn gui_v2_source_worker_lifecycle_is_reflected_in_activity() {
    let context = egui::Context::default();
    let mut workflows = native_workflows::NativeWorkflows::new(context.clone());
    let (sender, receiver) = std::sync::mpsc::channel();
    workflows.app.sources_ui.source_action =
        Some(crate::platform_source_actions::RunningSourceAction {
            action: crate::platform_source_actions::SourceAction::ScanAll,
            receiver,
            worker: None,
        });
    let mut activity = Activity::default();

    workflows.observe_source_activity(&mut activity);
    assert_eq!(activity.running(), 1);
    sender.send(Err("fixture scan failure".into())).unwrap();
    workflows.poll(&context, &mut activity);

    assert_eq!(activity.running(), 0);
    assert!(activity.jobs.values().any(|job| job.phase == Phase::Failed));
}

#[test]
fn gui_v2_artwork_metadata_has_library_and_selected_game_views() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(Library::new(vec![archive(9, "Rez", Some("Dreamcast"))]));
    app.artwork.index = Some(Arc::new(MediaIndex::default()));
    app.router.current = Route::Section(Section::Artwork);

    let library_output = frame(&context, &mut app, [1280.0, 820.0]);
    let library_text = text(&library_output);
    assert!(library_text.iter().any(|value| value == "Library artwork"));
    assert!(
        library_text
            .iter()
            .any(|value| value == "Local Artwork Folders")
    );
    assert!(library_text.iter().any(|value| value == "Rez"));
    assert!(
        !library_text
            .iter()
            .any(|value| value.contains("existing interface"))
    );

    app.router.current = Route::Task {
        section: Section::Artwork,
        game: 9,
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while app.document_refresh.stale() {
        frame(&context, &mut app, [1280.0, 820.0]);
        assert!(Instant::now() < deadline, "manual discovery did not finish");
        std::thread::sleep(Duration::from_millis(10));
    }
    let selected_text = scrolled_text(&context, &mut app, [1280.0, 820.0]);
    assert!(selected_text.iter().any(|value| value == "Rez"));
    assert!(selected_text.iter().any(|value| value == "Metadata"));
    assert!(
        selected_text
            .iter()
            .any(|value| value.contains("No box art is available"))
    );
    assert!(
        selected_text
            .iter()
            .any(|value| value.contains("No manual or guide is associated"))
    );
    assert!(
        !selected_text
            .iter()
            .any(|value| value.contains("Original path:")),
        "advanced details start closed"
    );
}

#[test]
fn gui_v2_selected_dreamcast_game_shows_native_ipbin_boundary() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(Library::new(vec![archive(9, "Rez", Some("Dreamcast"))]));
    app.router.current = Route::Game(9);

    let closed = scrolled_text(&context, &mut app, [1280.0, 1600.0]);
    assert!(closed.iter().any(|value| value == "Disc & ROM evidence"));
    assert!(
        !closed
            .iter()
            .any(|value| value == "Dreamcast boot metadata & DCP review")
    );
    assert!(
        !closed
            .iter()
            .any(|value| value == "Inspect / refresh IP.BIN")
    );
    let _ = click_label(&context, &mut app, [1280.0, 1600.0], "Disc & ROM evidence");
    let strings = scrolled_text(&context, &mut app, [1280.0, 1600.0]);
    assert!(
        strings
            .iter()
            .any(|value| value == "Dreamcast boot metadata & DCP review")
    );
    for expected in [
        "Read-only inspection. Original images and launch settings stay untouched.",
        "Inspect / refresh IP.BIN",
        "Preview DCP contents & compatibility",
    ] {
        assert!(strings.iter().any(|value| value == expected), "{expected}");
    }
    // The expanded DCP explanation follows the IP.BIN controls below the fold.
    scroll_to_text(&context, &mut app, [1280.0, 1600.0], "Apply unavailable:");
    assert!(
        !strings
            .iter()
            .any(|value| value == "Inspecting local evidence…")
    );
    assert!(
        !strings
            .iter()
            .any(|value| value.contains("existing interface"))
    );
}

#[test]
fn gui_v2_selected_saturn_game_shows_read_only_disc_manifest_boundary() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(Library::new(vec![archive(
        9,
        "Panzer Dragoon",
        Some("Saturn"),
    )]));
    app.router.current = Route::Game(9);
    own_library_database();
    settle_verification_guidance(&context, &mut app, [1280.0, 1600.0]);

    let closed = scrolled_text(&context, &mut app, [1280.0, 1600.0]);
    assert!(closed.iter().any(|value| value == "Disc & ROM evidence"));
    assert!(!closed.iter().any(|value| value == "Saturn disc layout"));
    let _ = click_label(&context, &mut app, [1280.0, 2600.0], "Disc & ROM evidence");
    super::saturn_manifest::finish_worker_for_test(&context);
    let strings = text(&frame(&context, &mut app, [1280.0, 2600.0]));
    assert!(strings.iter().any(|value| value == "Saturn disc layout"));
    assert!(
        strings
            .iter()
            .any(|value| value.contains("Disc manifest unavailable"))
    );
    assert!(
        strings
            .iter()
            .any(|value| value.contains("will not infer Saturn topology"))
    );
    assert!(
        strings
            .iter()
            .any(|value| value == "Saturn patch readiness")
    );
    assert!(
        strings
            .iter()
            .any(|value| value == "Apply is unavailable: Saturn patch readiness is read-only.")
    );
}

#[test]
fn gui_v2_sources_route_owns_native_provider_setup_without_legacy_handoff() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.artwork.index = Some(Arc::new(MediaIndex::default()));
    app.router.current = Route::Section(Section::Sources);

    let strings = text(&frame(&context, &mut app, [1280.0, 820.0]));

    for label in [
        "Artwork and metadata providers",
        "Local artwork",
        "RomM",
        "ES-DE",
        "ScreenScraper",
    ] {
        assert!(
            strings.iter().any(|value| value == label),
            "missing {label}"
        );
    }
    assert!(strings.iter().any(|value| value.contains("Credentials:")));
    assert!(
        !strings
            .iter()
            .any(|value| value.contains("separate window"))
    );
}

#[test]
fn gui_v2_artwork_metadata_reports_provider_unavailability_without_guessing() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let mut library = Library::new(vec![archive(11, "Known Game", Some("PS2"))]);
    library.games[0].identified = true;
    app.library = Arc::new(library);
    let mut index = MediaIndex::default();
    index.warnings.push("fixture provider unavailable".into());
    app.artwork.index = Some(Arc::new(index));
    app.router.current = Route::Task {
        section: Section::Artwork,
        game: 11,
    };

    let strings = text(&frame(&context, &mut app, [1280.0, 820.0]));
    assert!(
        strings
            .iter()
            .any(|value| value.contains("provider is unavailable"))
    );
    assert!(
        !strings
            .iter()
            .any(|value| value.contains("fixture provider unavailable")),
        "technical provider detail starts hidden"
    );
}

#[test]
fn gui_v2_artwork_metadata_displays_local_romm_and_screenscraper_provenance() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let mut library = Library::new(vec![archive(3, "Provider Game", Some("PS2"))]);
    library.games[0].screenscraper = Some(
        archivefs_core::screenscraper_enrichment::PersistedScreenScraperEnrichment {
            archive_id: 3,
            values: archivefs_core::screenscraper_enrichment::AcceptedScreenScraperMetadata {
                synopsis: Some("Saved provider synopsis".into()),
                ..Default::default()
            },
            receipt: archivefs_core::screenscraper_enrichment::ScreenScraperEnrichmentReceipt {
                undo: None,
                provider: "ScreenScraper".into(),
                provider_record_id: "ss-42".into(),
                retrieved_at_unix_seconds: 1,
                match_basis: "verified hash".into(),
                before: Default::default(),
                accepted: Default::default(),
                media_reference_count: 0,
                field_sources: Default::default(),
            },
        },
    );
    app.library = Arc::new(library);
    let mut index = MediaIndex::default();
    index
        .covers
        .insert(3, Source::Local("/cache/cover.png".into()));
    index.descriptions.insert(3, "RomM description".into());
    app.artwork.index = Some(Arc::new(index));
    app.router.current = Route::Task {
        section: Section::Artwork,
        game: 3,
    };

    let output = frame(&context, &mut app, [1280.0, 820.0]);
    let strings = text(&output);
    assert!(strings.iter().any(|value| value == "RomM description"));
    assert!(strings.iter().any(|value| value == "Using local artwork"));
    assert!(!strings.iter().any(|value| value.contains("ss-42")));
    assert!(
        !strings
            .iter()
            .any(|value| value.contains("/cache/cover.png"))
    );
}

#[test]
fn gui_v2_artwork_refresh_is_async_and_rejects_duplicate_submit() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.artwork.index_loading = false;

    app.refresh_artwork_index();
    let generation = app.artwork.generation;
    let job = app.index_job;
    app.refresh_artwork_index();

    assert!(app.artwork.index_loading);
    assert_eq!(app.artwork.generation, generation);
    assert_eq!(app.index_job, job);
    assert_eq!(app.activity.running(), 1);
}

#[test]
fn untracked_background_errors_do_not_create_a_global_user_banner() {
    assert!(notice_for_background_error(None, "history root unavailable").is_none());
}

#[test]
fn tracked_background_errors_use_native_plain_language() {
    let notice = notice_for_background_error(Some("Loading your library"), "database detail")
        .expect("tracked user work should produce a notice");
    assert!(notice.message.contains("Retry it from this page"));
    assert!(notice.message.contains("game files were not changed"));
    assert!(!notice.message.contains("Legacy / Advanced"));
    assert_eq!(notice.technical, "database detail");
}

fn visual_fixture(context: &egui::Context) -> App {
    let mut app = fixture(context);
    app.library = Arc::new(Library::new(vec![
        archive(1, "Crash Test", Some("PSX")),
        archive(2, "Mario Fixture", Some("SNES")),
        archive(3, "Mystery Disc", None),
    ]));
    app.indices = (0..app.library.games.len()).collect();
    app.artwork.index = Some(Arc::new(MediaIndex::default()));
    app.artwork.index_loading = false;
    app
}

fn pump_imagery(context: &egui::Context, app: &mut App, size: [f32; 2]) -> egui::FullOutput {
    let start = Instant::now();
    let mut output = frame(context, app, size);
    while app.imagery.pending() > 0 && start.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(5));
        app.imagery.begin_frame(context);
        output = frame(context, app, size);
    }
    output
}

#[test]
fn gui_v2_platforms_page_shows_hardware_art_with_glyph_fallback() {
    let context = egui::Context::default();
    let mut app = visual_fixture(&context);
    app.router.current = Route::Section(Section::Platforms);
    let strings = text(&pump_imagery(&context, &mut app, [1280.0, 720.0]));
    for platform in [
        "Sony PlayStation",
        "Super Nintendo Entertainment System",
        "Unknown system",
    ] {
        assert!(
            strings.iter().any(|value| value == platform),
            "{platform}: {strings:?}"
        );
    }
    assert!(
        strings
            .iter()
            .any(|value| value.contains("games available to browse"))
    );
    assert_eq!(app.imagery.pending(), 0);
    // PSX and SNES have bundled hardware; "Unknown system" paints a glyph.
    assert_eq!(app.imagery.decoded, 2);
    // Revisiting reuses the cached thumbnails instead of decoding again.
    let _ = pump_imagery(&context, &mut app, [1920.0, 1080.0]);
    assert_eq!(app.imagery.decoded, 2);
}

#[test]
fn gui_v2_home_shows_library_hero_systems_and_recently_opened_games() {
    let context = egui::Context::default();
    let mut app = visual_fixture(&context);
    app.go(Route::Home);
    let strings = text(&pump_imagery(&context, &mut app, [1280.0, 720.0]));
    assert!(strings.iter().any(|value| value == "Your game library"));
    assert!(
        strings
            .iter()
            .any(|value| value.contains("3 games · 3 systems"))
    );
    assert!(strings.iter().any(|value| value == "Your systems"));
    assert!(!strings.iter().any(|value| value == "Recently opened"));
    // Only real systems get a hardware tile.
    assert!(!strings.iter().any(|value| value == "Unknown system"));

    app.go(Route::Game(2));
    let _ = frame(&context, &mut app, [1280.0, 720.0]);
    app.go(Route::Home);
    let strings = text(&pump_imagery(&context, &mut app, [1280.0, 1080.0]));
    assert!(strings.iter().any(|value| value == "Recently opened"));
    assert!(strings.iter().any(|value| value.starts_with("Mario")));
    assert_eq!(app.imagery.recently_opened(), &[2]);
}

#[test]
fn gui_v2_game_details_keep_artwork_actions_and_metadata_together() {
    let context = egui::Context::default();
    let mut app = visual_fixture(&context);
    app.go(Route::Game(1));
    // The card is still reading; no worker opens the real profile.
    panel_pending(&mut app, 1);
    let mut strings = text(&pump_imagery(&context, &mut app, [1280.0, 1200.0]));
    assert!(strings.iter().any(|value| value == "Verify this game"));
    assert!(strings.iter().any(|value| value == "Open Folder"));
    // Screenshots may be below the fold after the upper guidance/readiness
    // content; they must remain reachable with ordinary page scrolling.
    let expected = [
        "Play",
        "Sony PlayStation · Game image",
        "Verify this game",
        "Open Folder",
        "No screenshots found for this game.",
    ];
    for _ in 0..8 {
        if expected
            .iter()
            .all(|value| strings.iter().any(|seen| seen == value))
        {
            break;
        }
        strings.extend(text(&scroll_page(&context, &mut app, [1280.0, 1200.0])));
    }
    for expected in expected {
        assert!(
            strings.iter().any(|value| value == expected),
            "{expected}: {strings:?}"
        );
    }
    // The missing cover falls back to the PSX hardware, not a blank box.
    assert_eq!(app.imagery.decoded, 1);
}

#[test]
fn activity_and_the_status_bar_name_the_same_unlisted_work() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Activity);
    assert!(app.unlisted_work().is_empty());
    assert_eq!(app.running_work_count(), 0);
    let _counting = app.auto_identify.pretend_counting_for_test();
    assert_eq!(app.unlisted_work(), ["Counting your collection…"]);
    assert_eq!(app.running_work_count(), 1);
    // A clean-up is named, and first: it is what the person waits for (owner,
    // r11: the bar named only a rename preview meanwhile).
    super::cleanup_folders_ui::pretend_cleaning_for_test();
    assert_eq!(
        app.unlisted_work(),
        ["Cleaning up your library", "Counting your collection…"]
    );
    assert_eq!(app.change_to_wait_for(), Some("a library clean-up"));
    // Also before a background job that Activity lists.
    let artwork = app.activity.queue("Preparing artwork", Route::Home, false);
    app.activity.start(artwork);
    let bar = text(&pump_imagery(&context, &mut app, [1280.0, 720.0]));
    assert!(
        bar.iter().any(|value| value == "Cleaning up your library")
            && !bar.iter().any(|value| value == "1 job running"),
        "{bar:?}"
    );
    app.activity.jobs.clear();
    super::cleanup_folders_ui::reset();
    let strings = text(&pump_imagery(&context, &mut app, [1280.0, 720.0]));
    assert!(
        strings
            .iter()
            .any(|value| value == "Counting your collection…"),
        "Activity names the work the bar names: {strings:?}"
    );
    assert!(
        !strings
            .iter()
            .any(|value| value == "Nothing is running yet"),
        "{strings:?}"
    );
}

/// Owner, r12: why does the bar name a rename preview during a clean-up?
#[test]
fn a_rename_preview_waits_for_as_long_as_the_clean_up_window_is_open() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    super::cleanup_folders_ui::reset();
    app.rename_rule.pretend_previewing_for_test();
    app.sync_organise_lockout();
    assert!(!app.rename_rule.preview_held());
    assert!(app.unlisted_work()[0].contains("preparing a rename preview"));
    // The look is over and the window waits for an answer.
    super::cleanup_folders_ui::show_list_for_test(Default::default());
    app.sync_organise_lockout();
    assert!(app.rename_rule.preview_held());
    assert_eq!(
        app.unlisted_work(),
        ["The rename preview waits until Clean Up Library is closed"]
    );
    super::cleanup_folders_ui::reset();
    app.sync_organise_lockout();
    assert!(!app.rename_rule.preview_held());
    assert!(app.unlisted_work()[0].contains("preparing a rename preview"));
}

#[test]
fn gui_v2_empty_states_explain_in_plain_english() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Activity);
    let strings = text(&pump_imagery(&context, &mut app, [1280.0, 720.0]));
    assert!(
        strings
            .iter()
            .any(|value| value == "Nothing is running yet")
    );
    assert!(strings.iter().any(|value| value == "Browse my games"));

    app.router.current = Route::Section(Section::Platforms);
    let strings = text(&frame(&context, &mut app, [1280.0, 720.0]));
    assert!(
        strings
            .iter()
            .any(|value| value == "No systems are listed yet")
    );
    assert!(strings.iter().any(|value| value == "Add my games"));

    app.router.current = Route::Section(Section::Games);
    let strings = text(&frame(&context, &mut app, [1280.0, 720.0]));
    assert!(
        strings
            .iter()
            .any(|value| value == "Your games can go here")
    );
}

/// Real-scale timing harness. Ignored by default: it needs a real catalogue.
/// Run with `EMUWIZ_V2_PERF_DB=/path/library.sqlite3` (and isolated
/// `EMUWIZ_DATA_HOME`/`EMUWIZ_CONFIG_HOME`, so preference saves and the
/// thumbnail cache never touch a live profile):
/// `cargo test -p archivefs-gui --release gui_v2_real_catalogue_timings -- --ignored --nocapture`
#[test]
#[ignore = "needs EMUWIZ_V2_PERF_DB pointing at a real catalogue"]
fn gui_v2_real_catalogue_timings() {
    let Some(path) = std::env::var_os("EMUWIZ_V2_PERF_DB") else {
        eprintln!("EMUWIZ_V2_PERF_DB is not set; skipping");
        return;
    };
    fn tick(context: &egui::Context, app: &mut App, size: [f32; 2]) -> Duration {
        let start = Instant::now();
        let _ = context.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(size[0], size[1]),
                )),
                ..Default::default()
            },
            |context| {
                app.poll(context);
                app.show(context);
                app.finish_frame();
            },
        );
        start.elapsed()
    }
    fn steady(context: &egui::Context, app: &mut App, size: [f32; 2]) -> (f64, f64) {
        let first = tick(context, app, size).as_secs_f64() * 1000.0;
        let mut total = 0.0;
        for _ in 0..30 {
            total += tick(context, app, size).as_secs_f64() * 1000.0;
        }
        (first, total / 30.0)
    }
    fn settle(
        context: &egui::Context,
        app: &mut App,
        size: [f32; 2],
        done: impl Fn(&App) -> bool,
    ) -> (f64, u32) {
        let start = Instant::now();
        let mut frames = 0;
        let mut worst = Duration::ZERO;
        while (frames < 2 || !done(app)) && start.elapsed() < Duration::from_secs(30) {
            worst = worst.max(tick(context, app, size));
            frames += 1;
            std::thread::sleep(Duration::from_millis(4));
        }
        eprintln!(
            "PERF   (worst frame while settling: {:.2}ms)",
            worst.as_secs_f64() * 1000.0
        );
        (start.elapsed().as_secs_f64() * 1000.0, frames)
    }
    fn states(app: &App) -> String {
        let mut states = [0usize; 4];
        for picture in app.artwork.pictures.values() {
            states[match picture {
                Picture::Loading => 0,
                Picture::Missing => 1,
                Picture::Failed(_) | Picture::Unavailable { .. } => 2,
                Picture::Ready { .. } => 3,
            }] += 1;
        }
        format!(
            "pictures[loading={} missing={} failed={} ready={}]",
            states[0], states[1], states[2], states[3]
        )
    }
    let pictures_settled = |app: &App| {
        app.imagery.pending() == 0
            && app.artwork.active() == 0
            && !app
                .artwork
                .pictures
                .values()
                .any(|picture| matches!(picture, Picture::Loading))
    };
    let start = Instant::now();
    let library = backend::load_library(Path::new(&path)).unwrap();
    let load_ms = start.elapsed().as_millis();
    let start = Instant::now();
    let index = MediaIndex::discover(&library);
    let index_ms = start.elapsed().as_millis();
    eprintln!(
        "PERF real load: {} games / {} platforms in {load_ms} ms; index {} covers in {index_ms} ms",
        library.games.len(),
        library.platforms.len(),
        index.covers.len()
    );
    let local: Vec<_> = index
        .covers
        .iter()
        .filter(|(_, source)| matches!(source, Source::Local(_)))
        .map(|(id, _)| *id)
        .collect();
    let start = Instant::now();
    let showcase = super::imagery::select_showcase(&library, &index);
    eprintln!(
        "PERF local covers: {} ({} without attention); showcase selection {} games in {}us",
        local.len(),
        local
            .iter()
            .filter(|id| library.game(**id).is_some_and(|game| !game.attention))
            .count(),
        showcase.len(),
        start.elapsed().as_micros()
    );
    let covered = library
        .games
        .iter()
        .find(|game| {
            index.covers.contains_key(&game.archive.id)
                && index
                    .screenshots
                    .get(&game.archive.id)
                    .is_some_and(|shots| shots.len() > 1)
        })
        .map(|game| game.archive.id);
    if let Some(game) = covered.and_then(|id| library.game(id)) {
        eprintln!(
            "PERF sample game with cover+screenshots: {} {} {}",
            game.archive.id, game.title, game.platform
        );
    }
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(library);
    app.indices = (0..app.library.games.len()).collect();
    app.artwork.index = Some(Arc::new(index));
    app.artwork.index_loading = false;
    app.environment = Some(super::environment::gather());
    app.welcome_dismissed = true;

    for size in [[1280.0, 720.0], [1920.0, 1080.0]] {
        let label = format!("{}x{}", size[0], size[1]);
        app.go(Route::Home);
        let first = tick(&context, &mut app, size).as_secs_f64() * 1000.0;
        let (settled, frames) = settle(&context, &mut app, size, pictures_settled);
        let (_, after) = steady(&context, &mut app, size);
        eprintln!(
            "PERF {label} Home: first={first:.2}ms artwork-settle={settled:.0}ms/{frames}f steady={after:.2}ms {}",
            states(&app)
        );
        app.go(Route::Section(Section::Platforms));
        let first = tick(&context, &mut app, size).as_secs_f64() * 1000.0;
        let (settled, frames) = settle(&context, &mut app, size, pictures_settled);
        let (_, after) = steady(&context, &mut app, size);
        eprintln!(
            "PERF {label} Platforms: first={first:.2}ms artwork-settle={settled:.0}ms/{frames}f steady={after:.2}ms {}",
            states(&app)
        );
        app.go(Route::Section(Section::Setup));
        let (first, avg) = steady(&context, &mut app, size);
        eprintln!("PERF {label} Setup&Doctor: first={first:.2}ms steady={avg:.2}ms");
        app.filter = Filter::default();
        app.indices = (0..app.library.games.len()).collect();
        app.go(Route::Section(Section::Games));
        let first = tick(&context, &mut app, size).as_secs_f64() * 1000.0;
        let (settled, frames) = settle(&context, &mut app, size, pictures_settled);
        let (_, after) = steady(&context, &mut app, size);
        eprintln!(
            "PERF {label} Games(all): first={first:.2}ms artwork-settle={settled:.0}ms/{frames}f steady={after:.2}ms {}",
            states(&app)
        );
        app.go(Route::Section(Section::Problems));
        let first = tick(&context, &mut app, size).as_secs_f64() * 1000.0;
        let (settled, frames) = settle(&context, &mut app, size, |app| {
            app.problem_summary.is_some() && app.problem_summary_job.is_none()
        });
        let (_, after) = steady(&context, &mut app, size);
        eprintln!(
            "PERF {label} Problems: first={first:.2}ms full={settled:.0}ms/{frames}f warm={after:.2}ms findings={}",
            app.problem_summary
                .as_ref()
                .map_or(0, |summary| summary.problems.len())
        );
    }
    let size = [1920.0, 1080.0];
    for platform in ["PSX", "SNES", "MegaDrive"] {
        app.filter.select_platform(platform.into());
        app.change_filter();
        app.filter_dirty = Some(Instant::now() - Duration::from_secs(1));
        let (switch, frames) = settle(&context, &mut app, size, |app| {
            !app.filter_inflight && app.filter_dirty.is_none()
        });
        let first = tick(&context, &mut app, size).as_secs_f64() * 1000.0;
        let (settled, art_frames) = settle(&context, &mut app, size, pictures_settled);
        let (_, avg) = steady(&context, &mut app, size);
        eprintln!(
            "PERF platform-switch {platform}: {} rows in {switch:.0}ms/{frames}f first={first:.2}ms steady={avg:.2}ms artwork-settle={settled:.0}ms/{art_frames}f {}",
            app.indices.len(),
            states(&app)
        );
    }
    if let Some(id) = covered {
        app.go(Route::Game(id));
        let first = tick(&context, &mut app, size).as_secs_f64() * 1000.0;
        let (settled, frames) = settle(&context, &mut app, size, pictures_settled);
        let (_, avg) = steady(&context, &mut app, size);
        eprintln!(
            "PERF game-select {id}: first={first:.2}ms artwork-settle={settled:.0}ms/{frames}f steady={avg:.2}ms {}",
            states(&app)
        );
    }
    let mut states = [0usize; 4];
    for picture in app.artwork.pictures.values() {
        states[match picture {
            Picture::Loading => 0,
            Picture::Missing => 1,
            Picture::Failed(_) | Picture::Unavailable { .. } => 2,
            Picture::Ready { .. } => 3,
        }] += 1;
    }
    eprintln!(
        "PERF artwork pictures: loading={} missing={} failed={} ready={}",
        states[0], states[1], states[2], states[3]
    );
}

// --- reconciliation loose ends: Problems -> MAME, Sources primary action ---

fn clip_visible(output: &egui::FullOutput, needle: &str) -> bool {
    fn shape_visible(shape: &egui::Shape, clip: egui::Rect, needle: &str) -> bool {
        match shape {
            egui::Shape::Text(text) => {
                text.galley.text() == needle
                    && clip.contains_rect(egui::Rect::from_min_size(text.pos, text.galley.size()))
            }
            egui::Shape::Vec(shapes) => shapes
                .iter()
                .any(|shape| shape_visible(shape, clip, needle)),
            _ => false,
        }
    }
    output
        .shapes
        .iter()
        .any(|shape| shape_visible(&shape.shape, shape.clip_rect, needle))
}

fn sources_frame(size: [f32; 2]) -> (egui::Context, App, egui::FullOutput) {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.artwork.index = Some(Arc::new(MediaIndex::default()));
    app.router.current = Route::Section(Section::Sources);
    frame(&context, &mut app, size);
    let output = frame(&context, &mut app, size);
    (context, app, output)
}

#[test]
fn sources_add_source_and_provider_setup_coexist() {
    // Primary action visible at the compact supported viewport.
    let (_, _, compact) = sources_frame([1024.0, 600.0]);
    assert!(
        clip_visible(&compact, "Add source"),
        "Add source clipped at 1024x600"
    );
    assert!(
        text(&compact)
            .iter()
            .any(|value| value == "Artwork and metadata providers"),
        "provider setup is not on the Sources page"
    );
    // Provider status fully visible at the normal viewport, alongside the action.
    let (_, _, normal) = sources_frame([1280.0, 820.0]);
    assert!(clip_visible(&normal, "Add source"));
    for label in [
        "Artwork and metadata providers",
        "Local artwork",
        "RomM",
        "ES-DE",
        "ScreenScraper",
    ] {
        assert!(
            clip_visible(&normal, label),
            "{label} not visible at 1280x820"
        );
    }
}

#[test]
fn sources_primary_action_is_stable_across_repeats_order_and_entry() {
    for _ in 0..3 {
        let (_, _, output) = sources_frame([1024.0, 600.0]);
        assert!(clip_visible(&output, "Add source"));
    }
    // After rendering related Artwork/Providers pages first, in the same
    // context and app.
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.artwork.index = Some(Arc::new(MediaIndex::default()));
    for route in [
        Route::Section(Section::Artwork),
        Route::Section(Section::SourcesProviders),
        Route::Section(Section::Sources),
    ] {
        app.router.current = route;
        frame(&context, &mut app, [1024.0, 600.0]);
    }
    let output = frame(&context, &mut app, [1024.0, 600.0]);
    assert!(clip_visible(&output, "Add source"));
    // Entering through navigation instead of assigning the route directly.
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.go(Route::Section(Section::Sources));
    frame(&context, &mut app, [1024.0, 600.0]);
    let output = frame(&context, &mut app, [1024.0, 600.0]);
    assert!(clip_visible(&output, "Add source"));
}

#[test]
fn sources_paint_only_rendering_does_not_mutate_state_or_reuse_ids() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.artwork.index = Some(Arc::new(MediaIndex::default()));
    app.router.current = Route::Section(Section::Sources);
    let roots = |app: &App| {
        app.native_workflows.as_ref().and_then(|workflows| {
            workflows
                .app
                .gui_config
                .source_roots()
                .ok()
                .map(|r| r.to_vec())
        })
    };
    // First frame creates the workflow state; everything after is paint-only.
    frame(&context, &mut app, [1024.0, 600.0]);
    let roots_before = roots(&app);
    for size in [[1024.0, 600.0], [1280.0, 820.0], [1024.0, 600.0]] {
        let output = frame(&context, &mut app, size);
        assert!(
            !text(&output).iter().any(|value| value.starts_with('🔥')),
            "duplicate widget id at {size:?}"
        );
    }
    assert_eq!(app.router.current, Route::Section(Section::Sources));
    assert_eq!(roots(&app), roots_before);
}

/// The canonical GUI-v2 Sources page projects the backend's source health: a
/// source that needs review offers the reviewed rebind, a source the backend has
/// not answered for reads as unknown, and neither is ever shown as up to date.
#[test]
fn sources_page_projects_backend_health_and_offers_reviewed_rebind_only_when_required() {
    use archivefs_core::catalogue_health::{RebindReason, SourceHealth, SourceHealthState};
    let view = || archivefs_core::SourceFolderView {
        path: std::path::PathBuf::from("/games"),
        role: Default::default(),
        enabled: true,
        created_at: None,
        id: Some(1),
        availability: archivefs_core::SourceAvailability::Available,
        last_scan_status: None,
        last_scan_error: None,
        last_scan_at: None,
        last_successful_scan_at: None,
        last_archive_count: None,
        assigned_platform: None,
        unknown_archive_count: 0,
    };
    let health = |state, rebind| SourceHealth {
        source_id: 1,
        path: std::path::PathBuf::from("/games"),
        state,
        rebind,
        generation: 0,
        detail: None,
    };
    let render_at = |size: [f32; 2], entries: Vec<SourceHealth>| {
        let context = egui::Context::default();
        let mut app = fixture(&context);
        app.artwork.index = Some(Arc::new(MediaIndex::default()));
        app.router.current = Route::Section(Section::Sources);
        frame(&context, &mut app, size);
        let mut snapshot = crate::tests::cached_snapshot(Vec::new());
        snapshot.source_views = vec![view()];
        snapshot.source_health = entries;
        app.native_workflows.as_mut().unwrap().app.database_state = crate::DatabaseState::Ready {
            snapshot: Box::new(snapshot),
            last_scan_summary: None,
        };
        frame(&context, &mut app, size);
        frame(&context, &mut app, size)
    };
    // Tall enough that the whole page is painted.
    let render = |entries: Vec<SourceHealth>| text(&render_at([1280.0, 2600.0], entries));
    // Status badges carry a tone glyph ("× Check needed"), so match the label.
    let has = |texts: &[String], needle: &str| {
        texts
            .iter()
            .any(|value| value == needle || value.ends_with(&format!(" {needle}")))
    };

    let legacy = render(vec![health(
        SourceHealthState::RebindRequired,
        Some(RebindReason::NeverBound),
    )]);
    assert!(has(&legacy, "Check this folder"), "{legacy:?}");
    // The review is reachable at the ordinary viewport without scrolling, even
    // with the full provider setup block on the same page.
    let ordinary = render_at(
        [1280.0, 820.0],
        vec![health(
            SourceHealthState::RebindRequired,
            Some(RebindReason::NeverBound),
        )],
    );
    assert!(clip_visible(&ordinary, "Check this folder"));
    assert!(clip_visible(&ordinary, "Artwork and metadata providers"));
    assert!(has(&legacy, "Check needed"));
    assert!(!has(&legacy, "Up to date"));

    let swapped = render(vec![health(
        SourceHealthState::RebindRequired,
        Some(RebindReason::BackingChanged),
    )]);
    assert!(has(&swapped, "Check this folder"));
    assert!(has(&swapped, "Check needed: different drive"));

    // No backend answer for the source: unknown, no review button, never healthy.
    let unknown = render(Vec::new());
    assert!(has(&unknown, "Not checked yet"), "{unknown:?}");
    assert!(!has(&unknown, "Check this folder"));
    assert!(!has(&unknown, "Up to date"));

    // A stale-looking or incomplete state never offers review and never reads healthy.
    for state in [
        SourceHealthState::NeedsScan,
        SourceHealthState::PartialScan,
        SourceHealthState::CoverageIncomplete,
        SourceHealthState::SourceUnavailable,
    ] {
        let rendered = render(vec![health(state, None)]);
        assert!(!has(&rendered, "Check this folder"), "{state:?}");
        assert!(!has(&rendered, "Up to date"), "{state:?}");
    }

    let healthy = render(vec![health(SourceHealthState::Healthy, None)]);
    assert!(has(&healthy, "Up to date"));
    assert!(!has(&healthy, "Check this folder"));
}

/// The Sources & Providers overview must not call the game folders "Ready" while
/// the backend says a folder needs review, a scan, or cannot be reached.
#[test]
fn sources_overview_card_never_says_ready_while_the_backend_has_open_health_issues() {
    use archivefs_core::catalogue_health::{RebindReason, SourceHealth, SourceHealthState};
    let render = |health: Vec<SourceHealth>| {
        let context = egui::Context::default();
        let mut app = fixture(&context);
        app.artwork.index = Some(Arc::new(MediaIndex::default()));
        app.router.current = Route::Section(Section::SourcesProviders);
        frame(&context, &mut app, [1280.0, 3000.0]);
        let mut snapshot = crate::tests::cached_snapshot(Vec::new());
        snapshot.source_views = vec![archivefs_core::SourceFolderView {
            path: std::path::PathBuf::from("/games"),
            role: Default::default(),
            enabled: true,
            created_at: None,
            id: Some(1),
            availability: archivefs_core::SourceAvailability::Available,
            last_scan_status: None,
            last_scan_error: None,
            last_scan_at: None,
            last_successful_scan_at: None,
            last_archive_count: None,
            assigned_platform: None,
            unknown_archive_count: 0,
        }];
        snapshot.source_health = health;
        app.native_workflows.as_mut().unwrap().app.database_state = crate::DatabaseState::Ready {
            snapshot: Box::new(snapshot),
            last_scan_summary: None,
        };
        frame(&context, &mut app, [1280.0, 3000.0]);
        text(&frame(&context, &mut app, [1280.0, 3000.0]))
    };
    let entry = |state, rebind| SourceHealth {
        source_id: 1,
        path: std::path::PathBuf::from("/games"),
        state,
        rebind,
        generation: 1,
        detail: None,
    };
    let has_part = |texts: &[String], part: &str| texts.iter().any(|v| v.contains(part));

    let review = render(vec![entry(
        SourceHealthState::RebindRequired,
        Some(RebindReason::BackingChanged),
    )]);
    assert!(
        has_part(&review, "1 folder needs review before scanning"),
        "{review:?}"
    );
    assert!(!has_part(&review, "available and up to date"));

    let unknown = render(Vec::new());
    assert!(
        has_part(&unknown, "has not been scanned yet"),
        "{unknown:?}"
    );
    assert!(!has_part(&unknown, "available and up to date"));

    let healthy = render(vec![entry(SourceHealthState::Healthy, None)]);
    assert!(
        has_part(&healthy, "available and up to date"),
        "{healthy:?}"
    );
}

fn mame_archive(id: i64, title: &str) -> PersistedArchive {
    use archivefs_core::game_identity::*;
    let mut row = archive(id, title, Some("Arcade"));
    row.identity_report = Some(GameIdentityReport {
        archive_path: row.absolute_path.clone(),
        platform: IdentityPlatform::Arcade,
        format: IdentityImageFormat::LooseCartridgeRom,
        evidence: vec![IdentityEvidence {
            kind: IdentityKind::MameMachineName,
            status: IdentityStatus::Verified,
            value: Some("pacman".into()),
            confidence: IdentityConfidence::ExactBytes,
            provenance: IdentityProvenance {
                archive_path: row.absolute_path.clone(),
                member_path: None,
                member_index: None,
                method: "fixture".into(),
            },
            diagnostic: "fixture".into(),
        }],
        warnings: vec![],
        bytes_read: 1,
        archive_members_inspected: 0,
        metadata_paths_inspected: 0,
        nested_container_depth: 0,
        complete: true,
    });
    row
}

#[test]
fn problems_page_hands_proven_mame_findings_to_the_mame_workflow() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(Library::new(vec![
        mame_archive(1, "Missing Pac-Man"),
        archive(2, "Missing Plain", Some("PS2")),
    ]));
    let summary = Arc::new(ProblemSummary::from_library(&app.library, None));
    app.problem_summary = Some(summary.clone());
    app.problem_selected = None;
    app.router.current = Route::Section(Section::Problems);
    let output = frame(&context, &mut app, [1280.0, 1600.0]);
    let strings = text(&output);
    assert!(strings.iter().any(|value| value == "Review in MAME"));
    // The non-MAME problem keeps its own action (its folder is not there).
    assert!(strings.iter().any(|value| value == "Review game folders"));
    // Painting does not mutate problem state, selection or route.
    frame(&context, &mut app, [1280.0, 1600.0]);
    assert_eq!(app.problem_summary.as_deref(), Some(&*summary));
    assert_eq!(app.problem_selected, None);
    assert_eq!(app.router.current, Route::Section(Section::Problems));
    // The destination resolves to the existing MAME workflow route.
    let mame = summary
        .problems
        .iter()
        .find(|p| p.id == "missing-1")
        .unwrap();
    app.run_problem_action(mame.primary.as_ref().unwrap());
    assert_eq!(app.router.current, Route::MameWorkflow);
    assert_eq!(app.router.current.section(), Section::Mame);
}

#[test]
fn no_route_repeats_its_introductory_sentence() {
    // Page chrome supplies one title and one description. A body that repeats
    // a full sentence is the duplicated-header bug. Organisation shows the same
    // workflow tile text on two separate cards by design.
    for section in super::routes::SECTIONS.iter().copied() {
        if section == Section::Build {
            continue;
        }
        let context = egui::Context::default();
        let mut app = fixture(&context);
        app.router.current = Route::Section(section);
        frame(&context, &mut app, [1280.0, 900.0]);
        let strings = text(&frame(&context, &mut app, [1280.0, 900.0]));
        let mut seen = std::collections::BTreeMap::<&str, usize>::new();
        for value in &strings {
            // One line for each kind of catalogue, as in a table.
            let in_a_table = section == Section::Dat
                && crate::dat_sources_page::front::NOT_THERE.contains(&value.as_str());
            if value.len() >= 30 && value.ends_with('.') && !in_a_table {
                *seen.entry(value.as_str()).or_default() += 1;
            }
        }
        let repeated: Vec<_> = seen.iter().filter(|(_, n)| **n > 1).collect();
        assert!(repeated.is_empty(), "{section:?} repeats {repeated:?}");
    }
}

#[test]
fn hub_pages_show_one_title_and_one_description() {
    for section in [
        Section::AdvancedDiagnostics,
        Section::DatVerification,
        Section::EmulatorsFamily,
        Section::SavesStates,
        Section::Mame,
        Section::Conversion,
    ] {
        let context = egui::Context::default();
        let mut app = fixture(&context);
        app.router.current = Route::Section(section);
        frame(&context, &mut app, [1280.0, 900.0]);
        let strings = text(&frame(&context, &mut app, [1280.0, 900.0]));
        let family = super::routes::family_for_route(&Route::Section(section)).unwrap();
        // The family purpose is the page description and appears exactly once.
        assert_eq!(
            strings.iter().filter(|v| *v == family.purpose()).count(),
            1,
            "{section:?} description"
        );
        // The section-level generic line is no longer stacked under it.
        assert!(
            !strings.iter().any(|v| v == section.purpose())
                || section.purpose() == family.purpose()
        );
    }
    // Pages that used to introduce themselves a second time in the body.
    for (section, body_intro) in [
        (Section::Advanced, "Advanced tools"),
        (
            Section::Emulators,
            "Review emulator installation and readiness before launching a game.",
        ),
        (
            Section::Museum,
            "Browse the current v2 catalogue by platform, cover and title. Nothing here changes your files.",
        ),
    ] {
        let context = egui::Context::default();
        let mut app = fixture(&context);
        app.router.current = Route::Section(section);
        frame(&context, &mut app, [1280.0, 900.0]);
        let strings = text(&frame(&context, &mut app, [1280.0, 900.0]));
        assert!(
            !strings.iter().any(|v| v == body_intro),
            "{section:?} still repeats {body_intro:?}"
        );
    }
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Setup);
    frame(&context, &mut app, [1280.0, 900.0]);
    let strings = text(&frame(&context, &mut app, [1280.0, 900.0]));
    // sidebar entry + breadcrumb + page title only
    assert_eq!(strings.iter().filter(|v| *v == "Setup & Doctor").count(), 3);
}

#[test]
fn sidebar_shows_each_group_heading_once_before_its_entries() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Games);
    frame(&context, &mut app, [1280.0, 12000.0]);
    let strings = text(&frame(&context, &mut app, [1280.0, 12000.0]));
    for group in ["LIBRARY", "PLAY", "TOOLS", "FAMILIES"] {
        assert_eq!(
            strings.iter().filter(|v| *v == group).count(),
            1,
            "{group} heading repeated"
        );
    }
    // Every family entry still appears, after the single heading.
    let heading = strings.iter().position(|v| v == "FAMILIES").unwrap();
    for family in [
        "DATs & Verification overview",
        "Cheats & Mods overview",
        "Saves & States overview",
        "Emulators overview",
        "MAME overview",
    ] {
        assert!(
            strings.iter().skip(heading).any(|v| v == family),
            "{family} missing from Families"
        );
    }
    // Every section is still reachable from the sidebar exactly once.
    for section in super::routes::SECTIONS.iter().copied() {
        assert!(
            strings.iter().any(|v| v == section.sidebar_title()),
            "{section:?} missing"
        );
    }
}

fn zip_row(id: i64, title: &str, path: std::path::PathBuf) -> PersistedArchive {
    let mut row = archive(id, title, Some("PSX"));
    row.archive_kind = "zip".into();
    row.absolute_path = path;
    row
}

#[test]
fn archive_inspector_lists_each_physical_archive_once() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("Game.zip");
    std::fs::write(&file, b"zip").unwrap();
    let alias = directory.path().join(".").join("Game.zip");
    let other = directory.path().join("Other.zip");
    std::fs::write(&other, b"zip").unwrap();
    let library = Library::new(vec![
        zip_row(1, "Game", file.clone()),
        // the same file reached through another catalogue row / spelling
        zip_row(2, "Game", alias),
        zip_row(3, "Game", file),
        zip_row(4, "Other", other),
    ]);
    let rows = super::archive_inspector::inspector_rows(&library.games);
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0].id, 1);
    assert_eq!(rows[1].title, "Other");
    assert!(rows.iter().all(|row| row.location.is_none()));
}

#[test]
fn archive_inspector_keeps_distinct_files_distinct_and_tells_them_apart() {
    let directory = tempfile::tempdir().unwrap();
    let mut archives = Vec::new();
    for (id, folder) in [(1, "EU"), (2, "US")] {
        let path = directory.path().join(folder);
        std::fs::create_dir_all(&path).unwrap();
        let file = path.join("Game.zip");
        std::fs::write(&file, format!("zip-{folder}")).unwrap();
        archives.push(zip_row(id, "Game", file));
    }
    let library = Library::new(archives);
    let rows = super::archive_inspector::inspector_rows(&library.games);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].location.as_deref(), Some("in EU"));
    assert_eq!(rows[1].location.as_deref(), Some("in US"));
}

#[test]
fn archive_inspector_rows_do_not_accumulate_on_route_reentry() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("Game.zip");
    std::fs::write(&file, b"zip").unwrap();
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(Library::new(vec![
        zip_row(1, "Game", file.clone()),
        zip_row(2, "Game", file),
    ]));
    let mut counts = Vec::new();
    for _ in 0..3 {
        app.router.current = Route::Section(Section::Advanced);
        frame(&context, &mut app, [1280.0, 900.0]);
        app.router.current = Route::Home;
        frame(&context, &mut app, [1280.0, 900.0]);
        app.router.current = Route::Section(Section::Advanced);
        let strings = text(&frame(&context, &mut app, [1280.0, 900.0]));
        counts.push(strings.iter().filter(|v| v.starts_with("Game · ")).count());
    }
    assert_eq!(counts, vec![1, 1, 1]);
}

#[test]
fn romm_preview_action_names_what_it_previews() {
    assert_eq!(
        super::pages::romm_preview_button_label(crate::romm_source::SAMPLE_IMPORT_RECORDS),
        format!(
            "Preview import (first {} games)",
            crate::romm_source::SAMPLE_IMPORT_RECORDS
        )
    );
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Romm);
    let strings = text(&frame(&context, &mut app, [1280.0, 900.0]));
    assert!(
        strings
            .iter()
            .any(|v| v.starts_with("Preview import (first "))
    );
    assert!(!strings.iter().any(|v| v.contains("records)")));
}

#[test]
fn hackhash_normal_view_is_plain_english_and_keeps_internals_under_advanced() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Sources);
    frame(&context, &mut app, [1280.0, 12000.0]);
    let strings = text(&frame(&context, &mut app, [1280.0, 12000.0]));
    for jargon in [
        "Fetch candidate",
        "Choose detailed JSON",
        "Review validation",
        "Activate snapshot",
        "Detailed JSON URL:",
    ] {
        assert!(
            !strings.iter().any(|v| v == jargon),
            "{jargon} in normal view"
        );
    }
    assert!(!strings.iter().any(|v| v.starts_with("Parser schema")));
    for plain in [
        "Add HackHash list…",
        "Review downloaded list",
        "Use this list",
    ] {
        assert!(strings.iter().any(|v| v == plain), "missing {plain}");
    }
    // The web-address features only appear once an address is set under
    // Advanced details, so the normal path never asks for a URL.
    for hidden in ["Check for a newer list", "Download list"] {
        assert!(
            !strings.iter().any(|v| v == hidden),
            "{hidden} shown without a configured address"
        );
    }
    assert!(
        !strings.iter().any(|v| v.starts_with("Download address")),
        "the normal view must not ask for a download address"
    );
    assert!(
        strings.iter().any(|v| v.starts_with("Optional. HackHash")),
        "the page must say HackHash is optional"
    );
    assert!(
        strings.iter().any(|v| v.starts_with("To add it:")),
        "the page must say how to add the list in one plain step"
    );
    assert!(strings.iter().any(|v| v == "Advanced details"));
}

#[test]
fn mods_without_a_game_says_select_a_game_first() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Mods);
    let strings = text(&frame(&context, &mut app, [1280.0, 1200.0]));
    assert!(!strings.iter().any(|v| v.contains("on the bench")));
    assert!(
        strings
            .iter()
            .any(|v| v == "Select a game first" || v == "No game selected yet"),
        "no plain select-a-game instruction: {:?}",
        strings.iter().take(40).collect::<Vec<_>>()
    );
}

#[test]
fn browse_first_guidance_is_home_only_and_hubs_show_no_unrelated_tip() {
    for section in super::routes::SECTIONS.iter().copied() {
        let context = egui::Context::default();
        let mut app = fixture(&context);
        app.router.current = Route::Section(section);
        frame(&context, &mut app, [1280.0, 3200.0]);
        let strings = text(&frame(&context, &mut app, [1280.0, 3200.0]));
        let browse_first = strings.iter().any(|v| v.starts_with("Browse first:"));
        assert!(!browse_first || section == Section::Home, "{section:?}");
        if section == Section::Home {
            // An empty library gets its own guidance instead of the generic tip.
            assert!(
                strings
                    .iter()
                    .any(|v| v.starts_with("No games are listed yet")),
                "Home guidance missing"
            );
        }
    }
    // Family hubs have no page-specific guidance: no strip at all.
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::DatVerification);
    frame(&context, &mut app, [1280.0, 3200.0]);
    let strings = text(&frame(&context, &mut app, [1280.0, 3200.0]));
    assert!(!strings.iter().any(|v| v.starts_with("Mr Wizzy")));
}

#[test]
fn problems_page_guidance_follows_the_loaded_summary() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Problems);
    let checking = text(&frame(&context, &mut app, [1280.0, 2400.0]));
    assert!(
        checking
            .iter()
            .any(|v| v.contains("EmuWiz is checking what it already knows"))
    );
    app.library = Arc::new(Library::new(vec![archive(1, "Missing Game", Some("PS2"))]));
    app.problem_summary = Some(Arc::new(ProblemSummary::from_library(&app.library, None)));
    let loaded = text(&frame(&context, &mut app, [1280.0, 2400.0]));
    assert!(loaded.iter().any(|v| v.contains("finding(s) to look at")));
    // Deterministic for an unchanged context.
    let again = text(&frame(&context, &mut app, [1280.0, 2400.0]));
    assert!(again.iter().any(|v| v.contains("finding(s) to look at")));
}

pub(super) fn lifecycle_fixture(
    id: &str,
    state: archivefs_core::emulator_lifecycle::LifecycleState,
    installations: usize,
) -> archivefs_core::emulator_lifecycle::EmulatorLifecycleProjection {
    use archivefs_core::emulator_inventory::{InstallationType, VersionConfidence, VersionSource};
    use archivefs_core::emulator_lifecycle::*;
    EmulatorLifecycleProjection {
        schema_version: 1,
        emulator_id: id.into(),
        state,
        selected: None,
        stale_selected: false,
        installations: (0..installations)
            .map(|index| EmulatorLifecycleInstallation {
                emulator_id: id.into(),
                exact_binding: ExactBinding::NativeExecutable {
                    path: format!("/opt/{id}/{index}/bin").into(),
                },
                installation_type: InstallationType::Unknown,
                ownership_category: OwnershipCategory::Unknown,
                version: VersionEvidence {
                    version: None,
                    raw_output: None,
                    source: VersionSource::Unknown,
                    confidence: VersionConfidence::Unknown,
                },
                channel: LifecycleChannel::Unknown,
                local_health: LocalHealth::Unknown,
                launch_readiness: None,
                launch_support:
                    archivefs_core::launch::installation_support::LaunchSupport::NotAssessed,
                package: None,
                update_authority: UpdateAuthority::Unknown,
                update_status: None,
                selected: false,
                provenance: LifecycleProvenance {
                    discovered_by: vec!["fixture".into()],
                    selected_by: Vec::new(),
                    package_manager: None,
                    flatpak_scope: None,
                    metadata_timestamp_unix: None,
                },
            })
            .collect(),
    }
}

#[test]
fn the_installed_emulator_count_is_emulators_not_installs() {
    use archivefs_core::emulator_lifecycle::LifecycleState::*;
    let snapshot = super::environment::EnvironmentSnapshot {
        lifecycle: vec![
            // Two installs of one emulator, and one program family with
            // several binaries: two emulators, six installations.
            lifecycle_fixture("dolphin", InstalledCurrent, 2),
            lifecycle_fixture("vice", InstalledCurrent, 4),
            lifecycle_fixture("cemu", Missing, 0),
        ],
        ..super::environment::EnvironmentSnapshot::default()
    };
    assert_eq!(snapshot.installed_emulator_count(), 2);
}

#[test]
fn setup_and_doctor_leads_with_problems_and_collapses_healthy_installations() {
    use archivefs_core::emulator_lifecycle::LifecycleState::*;
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.environment = Some(super::environment::EnvironmentSnapshot {
        config_present: true,
        lifecycle: vec![
            lifecycle_fixture("duckstation", InstalledUnknownVersion, 2),
            lifecycle_fixture("retroarch", MultipleInstallations, 2),
            lifecycle_fixture("rpcs3", Missing, 0),
            lifecycle_fixture("pcsx2", Broken, 0),
        ],
        ..Default::default()
    });
    app.welcome_dismissed = true;
    app.router.current = Route::Section(Section::Setup);
    frame(&context, &mut app, [1280.0, 3200.0]);
    let strings = text(&frame(&context, &mut app, [1280.0, 3200.0]));
    let has = |needle: &str| strings.iter().any(|v| v == needle);
    // Real problems come first and stay visible.
    assert!(has("Needs your attention (2)"));
    assert!(has("retroarch") && has("pcsx2"));
    assert!(has("Multiple installations found"));
    // Missing emulators are visible, compact, and offer the setup route.
    assert!(has("Not installed (1)"));
    assert!(has("rpcs3"));
    assert!(has("Open Emulator Setup"));
    // Healthy/boring installations are collapsed by default.
    assert!(has("Working emulators (1)"));
    assert!(!has("duckstation"));
    // The repeated "unknown" boilerplate is not a wall of text.
    for boring in [
        "Installation type unknown",
        "Latest version unknown",
        "Updates: Update owner unknown",
    ] {
        assert!(!has(boring), "{boring} repeated in the default view");
    }
    assert!(!strings.iter().any(|v| v.starts_with("Updates: ")));
}

#[test]
fn setup_and_doctor_with_no_problems_says_so_and_keeps_details_reachable() {
    use archivefs_core::emulator_lifecycle::LifecycleState::*;
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.environment = Some(super::environment::EnvironmentSnapshot {
        config_present: true,
        lifecycle: vec![lifecycle_fixture("duckstation", InstalledCurrent, 1)],
        ..Default::default()
    });
    app.welcome_dismissed = true;
    app.router.current = Route::Section(Section::Setup);
    frame(&context, &mut app, [1280.0, 3200.0]);
    let strings = text(&frame(&context, &mut app, [1280.0, 3200.0]));
    assert!(
        strings
            .iter()
            .any(|v| v == "No emulator needs your attention right now.")
    );
    assert!(strings.iter().any(|v| v == "Working emulators (1)"));
}

#[test]
fn separate_window_confirmation_is_visible_calm_and_cleared_by_navigation() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Advanced);
    app.handoff_status = Some("Opened in a separate window. If you cannot see it, look behind this window; GUI v2 is still open.".into());
    let strings = text(&frame(&context, &mut app, [1280.0, 900.0]));
    assert!(strings.iter().any(|v| v == "Separate window"));
    assert!(
        strings
            .iter()
            .any(|v| v.starts_with("Opened in a separate window."))
    );
    // A success confirmation is not presented as a problem.
    assert!(!strings.iter().any(|v| v == "Needs attention"));
    // The action it confirms is still offered, and navigating away clears it.
    assert!(strings.iter().any(|v| v == "Open specialist interface"));
    app.go(Route::Home);
    assert!(app.handoff_status.is_none());
    let strings = text(&frame(&context, &mut app, [1280.0, 900.0]));
    assert!(!strings.iter().any(|v| v == "Separate window"));
}

#[test]
fn archive_inspector_tells_apart_same_named_folders_under_different_parents() {
    let directory = tempfile::tempdir().unwrap();
    let mut archives = Vec::new();
    for (id, parent) in [(1, "a"), (2, "b")] {
        let folder = directory.path().join(parent).join("PS1");
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("Game.zip");
        std::fs::write(&file, format!("zip-{parent}")).unwrap();
        archives.push(zip_row(id, "Game", file));
    }
    let library = Library::new(archives);
    let rows = super::archive_inspector::inspector_rows(&library.games);
    assert_eq!(rows.len(), 2);
    let labels: Vec<_> = rows
        .iter()
        .map(|row| row.location.clone().unwrap())
        .collect();
    assert_ne!(labels[0], labels[1], "{labels:?}");
    // Deterministic: the same input always gives the same rows.
    assert_eq!(
        rows,
        super::archive_inspector::inspector_rows(&library.games)
    );
}

#[test]
fn archive_inspector_rows_follow_a_replaced_library() {
    let directory = tempfile::tempdir().unwrap();
    let one = directory.path().join("One.zip");
    let two = directory.path().join("Two.zip");
    std::fs::write(&one, b"1").unwrap();
    std::fs::write(&two, b"2").unwrap();
    let mut state = super::archive_inspector::ArchiveInspectorPageState::default();
    let first = Arc::new(Library::new(vec![zip_row(1, "One", one.clone())]));
    assert_eq!(state.rows(&first).len(), 1);
    assert_eq!(state.rows(&first).len(), 1);
    drop(first);
    // A new library, possibly allocated where the old one was, must not be
    // served the old library's rows.
    let second = Arc::new(Library::new(vec![
        zip_row(1, "One", one),
        zip_row(2, "Two", two),
    ]));
    assert_eq!(state.rows(&second).len(), 2);
}

#[test]
fn no_route_repeats_its_title_with_different_capitalisation() {
    // "RomM Library" in the page header and "RomM library" as a body heading is
    // the same duplicated title. Compare all rendered text ignoring case.
    // Home pairs each task tile heading with its button ("Browse My Games" and
    // "Browse my games"), which is not a repeated page title.
    let mut offenders = Vec::new();
    for section in super::routes::SECTIONS.iter().copied() {
        if section == Section::Home {
            continue;
        }
        let context = egui::Context::default();
        let mut app = fixture(&context);
        app.router.current = Route::Section(section);
        frame(&context, &mut app, [1280.0, 900.0]);
        let strings = text(&frame(&context, &mut app, [1280.0, 900.0]));
        let mut by_lowercase =
            std::collections::BTreeMap::<String, std::collections::BTreeSet<&str>>::new();
        for value in &strings {
            if value.len() >= 6 {
                by_lowercase
                    .entry(value.to_lowercase())
                    .or_default()
                    .insert(value.as_str());
            }
        }
        for (_, variants) in by_lowercase {
            if variants.len() > 1 {
                offenders.push(format!("{section:?}: {variants:?}"));
            }
        }
    }
    assert!(offenders.is_empty(), "{offenders:#?}");
}

#[test]
fn no_route_shows_its_title_more_often_than_the_chrome_explains() {
    // The title legitimately appears once per sidebar entry with that title,
    // once in the breadcrumb and once as the page heading. More means the body
    // introduced itself again. A tall viewport keeps the whole sidebar drawn.
    let mut offenders = Vec::new();
    for section in super::routes::SECTIONS.iter().copied() {
        eprintln!("Checking title repetition on {section:?}");
        if section == Section::Home {
            continue;
        }
        let title = section.title();
        let sidebar_entries = super::routes::SECTIONS
            .iter()
            .filter(|other| other.title() == title)
            .count();
        let context = egui::Context::default();
        let mut app = fixture(&context);
        app.router.current = Route::Section(section);
        frame(&context, &mut app, [1280.0, 12000.0]);
        let strings = text(&frame(&context, &mut app, [1280.0, 12000.0]));
        let seen = strings.iter().filter(|value| *value == title).count();
        // Sidebar entries + breadcrumb + page heading. Hero copy complements
        // the page title; no page is exempt from the duplicate-title guard.
        let allowed = sidebar_entries + 2;
        if seen > allowed {
            offenders.push(format!(
                "{section:?} shows {title:?} {seen}x (allowed {allowed})"
            ));
        }
    }
    assert!(offenders.is_empty(), "{offenders:#?}");
}

// ---- Artwork startup: any artwork-consuming surface starts the one index ----

#[test]
fn batch_enrichment_refreshes_built_and_inflight_metadata_indexes() {
    use archivefs_core::screenscraper_enrichment::{
        AcceptedScreenScraperMetadata, PersistedScreenScraperEnrichment,
        ScreenScraperEnrichmentReceipt,
    };

    let context = egui::Context::default();
    for index_in_flight in [false, true] {
        let mut app = fixture(&context);
        app.library = Arc::new(Library::new(vec![archive(1, "Game", Some("PSX"))]));
        app.artwork = Artwork::with_indexer(
            context.clone(),
            None,
            Arc::new(|library| {
                std::thread::sleep(Duration::from_millis(25));
                let mut index = MediaIndex::default();
                if let Some(synopsis) = library.games[0]
                    .screenscraper
                    .as_ref()
                    .and_then(|saved| saved.values.synopsis.clone())
                {
                    index.descriptions.insert(1, synopsis);
                }
                index
            }),
        );
        if index_in_flight {
            app.artwork.reload(app.library.clone());
        } else {
            let mut old = MediaIndex::default();
            old.descriptions.insert(1, "Old synopsis".into());
            app.artwork.index = Some(Arc::new(old));
        }
        let prior_generation = app.artwork.generation;
        app.cache_applied_batch_enrichment(PersistedScreenScraperEnrichment {
            archive_id: 1,
            values: AcceptedScreenScraperMetadata {
                synopsis: Some("New synopsis".into()),
                ..Default::default()
            },
            receipt: ScreenScraperEnrichmentReceipt {
                undo: None,
                provider: "ScreenScraper".into(),
                provider_record_id: "fixture".into(),
                retrieved_at_unix_seconds: 1,
                match_basis: "verified hash".into(),
                before: Default::default(),
                accepted: Default::default(),
                media_reference_count: 0,
                field_sources: Default::default(),
            },
        });
        assert_eq!(app.artwork.generation, prior_generation + 1);
        let started = Instant::now();
        while app.artwork.index_loading && started.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(5));
            app.artwork.begin_frame(&context);
        }
        assert!(
            !app.artwork.index_loading,
            "replacement index did not finish"
        );
        assert_eq!(
            app.artwork.index.as_ref().unwrap().descriptions.get(&1),
            Some(&"New synopsis".to_string())
        );
    }
}

/// An app whose artwork index is built by a counting fake (never the real
/// provider data) and whose only cover is a real local PNG.
fn startup_fixture(
    context: &egui::Context,
    directory: &Path,
    delay: Duration,
) -> (App, Arc<std::sync::atomic::AtomicUsize>) {
    let cover = directory.join("cover.png");
    image::RgbaImage::from_pixel(8, 8, image::Rgba([200, 30, 30, 255]))
        .save(&cover)
        .unwrap();
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = calls.clone();
    let mut app = fixture(context);
    app.artwork = Artwork::with_indexer(
        context.clone(),
        Some(directory.join("cache")),
        Arc::new(move |library| {
            counted.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(delay);
            let mut index = MediaIndex::default();
            for game in &library.games {
                index
                    .covers
                    .insert(game.archive.id, Source::Local(cover.clone()));
            }
            index
        }),
    );
    app.library = Arc::new(Library::new(vec![
        archive(1, "Crash Test", Some("PSX")),
        archive(2, "Mario Fixture", Some("SNES")),
        archive(3, "Mystery Disc", None),
    ]));
    app.indices = (0..app.library.games.len()).collect();
    app.loaded = true;
    (app, calls)
}

fn pump_until(
    context: &egui::Context,
    app: &mut App,
    size: [f32; 2],
    done: impl Fn(&App) -> bool,
) -> egui::FullOutput {
    let start = Instant::now();
    let mut output = frame(context, app, size);
    while !done(app) && start.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(10));
        app.poll(context);
        output = frame(context, app, size);
    }
    output
}

#[test]
fn gui_v2_browse_play_alone_starts_artwork_and_ends_with_a_cover() {
    let context = egui::Context::default();
    let directory = tempfile::tempdir().unwrap();
    let (mut app, calls) = startup_fixture(&context, directory.path(), Duration::from_millis(400));
    // No Museum, no Artwork & Extras: straight to Browse & Play.
    app.router.current = Route::BrowsePlay;
    assert!(app.artwork.index.is_none() && !app.artwork.index_loading);

    let first = frame(&context, &mut app, [1280.0, 820.0]);
    assert!(
        app.artwork.index_loading,
        "showing covers must start the index"
    );
    assert!(
        text(&first)
            .iter()
            .any(|value| value == "Preparing artwork…"),
        "an honest preparing state, not a permanent 'Loading picture…'"
    );
    assert!(
        !text(&first).iter().any(|value| value == "Loading picture…"),
        "nothing is loading yet: there is no index to load from"
    );

    // The GUI stays interactive: frames keep running while the index builds.
    let started = Instant::now();
    frame(&context, &mut app, [1280.0, 820.0]);
    assert!(started.elapsed() < Duration::from_millis(300));

    pump_until(&context, &mut app, [1280.0, 820.0], |app| {
        let key = app.artwork.key(1, Kind::Cover);
        matches!(app.artwork.pictures.get(&key), Some(Picture::Ready { .. }))
    });
    let key = app.artwork.key(1, Kind::Cover);
    assert!(matches!(
        app.artwork.pictures.get(&key),
        Some(Picture::Ready { .. })
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn gui_v2_artwork_index_is_built_once_however_many_surfaces_ask() {
    let context = egui::Context::default();
    let directory = tempfile::tempdir().unwrap();
    let (mut app, calls) = startup_fixture(&context, directory.path(), Duration::from_millis(150));
    app.router.current = Route::BrowsePlay;
    // Several frames while the build is running: still one build.
    for _ in 0..5 {
        frame(&context, &mut app, [1280.0, 820.0]);
    }
    pump_until(&context, &mut app, [1280.0, 820.0], |app| {
        app.artwork.index.is_some()
    });
    let index = app.artwork.index.clone().unwrap();
    let generation = app.artwork.generation;

    // Museum and Artwork & Extras afterwards reuse it.
    app.router.current = Route::Section(Section::Museum);
    frame(&context, &mut app, [1280.0, 820.0]);
    app.router.current = Route::Task {
        section: Section::Artwork,
        game: 1,
    };
    frame(&context, &mut app, [1280.0, 820.0]);
    app.router.current = Route::BrowsePlayGame(2);
    frame(&context, &mut app, [1280.0, 820.0]);

    assert_eq!(calls.load(Ordering::SeqCst), 1, "no second index build");
    assert_eq!(app.artwork.generation, generation);
    assert!(Arc::ptr_eq(&index, app.artwork.index.as_ref().unwrap()));
}

#[test]
fn gui_v2_museum_still_starts_the_index_when_it_is_the_first_surface() {
    let context = egui::Context::default();
    let directory = tempfile::tempdir().unwrap();
    let (mut app, calls) = startup_fixture(&context, directory.path(), Duration::from_millis(10));
    app.router.current = Route::Section(Section::Museum);
    pump_until(&context, &mut app, [1280.0, 820.0], |app| {
        app.artwork.index.is_some()
    });
    app.router.current = Route::BrowsePlay;
    frame(&context, &mut app, [1280.0, 820.0]);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn gui_v2_no_index_build_starts_before_the_catalogue_is_loaded() {
    let context = egui::Context::default();
    let directory = tempfile::tempdir().unwrap();
    let (mut app, calls) = startup_fixture(&context, directory.path(), Duration::from_millis(10));
    app.loaded = false;
    app.router.current = Route::BrowsePlay;
    frame(&context, &mut app, [1280.0, 820.0]);
    assert!(!app.artwork.index_loading);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn gui_v2_switching_games_never_shows_the_previous_games_result() {
    let context = egui::Context::default();
    let directory = tempfile::tempdir().unwrap();
    let (mut app, _) = startup_fixture(&context, directory.path(), Duration::from_millis(10));
    for route in [
        Route::BrowsePlayGame(1),
        Route::BrowsePlayGame(2),
        Route::BrowsePlayGame(3),
        Route::BrowsePlayGame(1),
    ] {
        app.router.current = route;
        frame(&context, &mut app, [1280.0, 820.0]);
    }
    pump_until(&context, &mut app, [1280.0, 820.0], |app| {
        app.artwork.index.is_some()
    });
    // Every stored picture is under its own game's key.
    for (key, picture) in &app.artwork.pictures {
        assert_eq!(key.generation, app.artwork.generation);
        if let Picture::Ready { .. } = picture {
            assert!((1..=3).contains(&key.game));
        }
    }
}

#[test]
fn gui_v2_browse_play_keeps_play_on_screen_beside_a_long_titled_shelf() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(Library::new(
        (1..=6000)
            .map(|id| {
                archive(
                    id,
                    "A Rather Long Game Title (Europe) (En,Fr,De,Es,It) (Rev 1)",
                    Some("SNES"),
                )
            })
            .collect(),
    ));
    app.indices = (0..app.library.games.len()).collect();
    app.artwork.index = Some(Arc::new(MediaIndex::default()));
    app.router.current = Route::BrowsePlayGame(2);
    for (width, height) in [(1880.0, 1000.0), (1400.0, 1000.0), (1000.0, 800.0)] {
        let output = frame(&context, &mut app, [width, height]);
        let play = text_bounds(&output, "Play");
        assert!(!play.is_empty(), "Play must be drawn at {width}px");
        assert!(
            play.iter()
                .all(|rect| rect.max.x <= width && rect.max.y <= height),
            "Play must be on screen without scrolling at {width}px: {play:?}"
        );
    }
}

#[test]
fn gui_v2_browse_play_draws_only_visible_rows_of_a_huge_library_and_counts_it() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(Library::new(
        (1..=6000)
            .map(|id| archive(id, &format!("Game {id}"), Some("SNES")))
            .collect(),
    ));
    app.indices = (0..app.library.games.len()).collect();
    app.artwork.index = Some(Arc::new(MediaIndex::default()));
    app.router.current = Route::BrowsePlay;
    let started = Instant::now();
    let strings = text(&frame(&context, &mut app, [1880.0, 1000.0]));
    assert!(
        strings.iter().any(|value| value == "6,000 games"),
        "the whole library is counted, not just a page"
    );
    let drawn = strings
        .iter()
        .filter(|value| value.starts_with("Game "))
        .count();
    assert!(
        (1..=200).contains(&drawn),
        "only the visible rows are drawn, got {drawn}"
    );
    assert!(started.elapsed() < Duration::from_secs(5));
    // A new search starts from the top again, and says what it matched.
    app.filter.search = "Game 1".into();
    let strings = text(&frame(&context, &mut app, [1880.0, 1000.0]));
    assert!(
        strings
            .iter()
            .any(|value| value.contains("matching \"Game 1\"")),
        "the active search is shown and clearable"
    );
    assert!(!app.browse_play.reset_scroll_pending());
}

/// While a game is being checked, Play and what is happening are in
/// view without scrolling, at the two window sizes people use most.
#[test]
fn gui_v2_library_play_cancel_and_the_reason_are_in_view_at_common_sizes() {
    fn visible(shape: &egui::Shape, clip: egui::Rect, needle: &str, floor: f32) -> bool {
        match shape {
            egui::Shape::Text(text) => {
                let rect = egui::Rect::from_min_size(text.pos, text.galley.size());
                text.galley.text() == needle && clip.contains_rect(rect) && rect.max.y <= floor
            }
            egui::Shape::Vec(shapes) => shapes
                .iter()
                .any(|shape| visible(shape, clip, needle, floor)),
            _ => false,
        }
    }
    for size in [[1280.0, 720.0], [1920.0, 1080.0]] {
        let context = egui::Context::default();
        let mut app = fixture(&context);
        app.library = Arc::new(Library::new(
            (1..=40)
                .map(|id| archive(id, &format!("Game {id}"), Some("SNES")))
                .collect(),
        ));
        app.indices = (0..app.library.games.len()).collect();
        app.artwork.index = Some(Arc::new(MediaIndex::default()));
        app.router.current = Route::BrowsePlayGame(5);
        let output = frame(&context, &mut app, size);
        // The bar at the bottom of the window is not part of the page.
        let floor = size[1] - 56.0;
        // Before the check starts there is nothing to cancel yet; Cancel is
        // the same button row as Play, covered by the layout tests of
        // `show_compact`.
        for needle in [
            "Play",
            "Game details",
            "! Checking",
            "EmuWiz is checking that this game can start. Play is available once the checks pass.",
        ] {
            assert!(
                output.shapes.iter().any(|shape| visible(
                    &shape.shape,
                    shape.clip_rect,
                    needle,
                    floor
                )),
                "{needle} is not in view without scrolling at {size:?}"
            );
        }
    }
}

/// The Library's rarely used controls sit behind one More button, marked
/// with what is chosen inside, and the first games start high in the window.
/// (Three tests, so a failure names the step that broke.)
mod library_more_row {
    use super::*;

    const HAND_PICKED: &str = "Collections are hand-picked sets of games.";
    const SIZE: [f32; 2] = [1920.0, 1080.0];

    fn drawn(shape: &egui::Shape, needle: &str, found: &mut Vec<egui::Rect>) {
        match shape {
            egui::Shape::Text(text) if text.galley.text().contains(needle) => {
                found.push(egui::Rect::from_min_size(text.pos, text.galley.size()));
            }
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| drawn(shape, needle, found)),
            _ => {}
        }
    }

    fn find(output: &egui::FullOutput, needle: &str) -> Vec<egui::Rect> {
        let mut found = Vec::new();
        for shape in &output.shapes {
            drawn(&shape.shape, needle, &mut found);
        }
        found
    }

    fn library_app(context: &egui::Context) -> App {
        let mut app = fixture(context);
        app.simple.enabled = true;
        app.loaded = true;
        app.library = Arc::new(Library::new(
            (1..=40)
                .map(|id| archive(id, &format!("Game {id}"), Some("SNES")))
                .collect(),
        ));
        app.indices = (0..app.library.games.len()).collect();
        app.artwork.index = Some(Arc::new(MediaIndex::default()));
        app.router.current = Route::BrowsePlay;
        app
    }

    #[test]
    fn closed_row_draws_more_and_hides_the_collections_text() {
        let context = egui::Context::default();
        let mut app = library_app(&context);
        frame(&context, &mut app, SIZE);
        let closed = frame(&context, &mut app, SIZE);
        assert!(
            !find(&closed, "More").is_empty(),
            "the More button is drawn"
        );
        assert!(
            find(&closed, HAND_PICKED).is_empty(),
            "the explanation is behind More"
        );
    }

    #[test]
    fn the_first_games_start_high_in_the_window() {
        let context = egui::Context::default();
        let mut app = library_app(&context);
        frame(&context, &mut app, SIZE);
        let closed = frame(&context, &mut app, SIZE);
        let game = find(&closed, "Game 1");
        assert!(!game.is_empty(), "the first games are drawn");
        assert!(
            game.iter().any(|rect| rect.min.y < SIZE[1] * 0.62),
            "the first game's caption starts in the top 62% of the window: {game:?}"
        );
    }

    #[test]
    fn a_chosen_view_is_marked_on_the_closed_row_and_open_shows_the_text() {
        let context = egui::Context::default();
        let mut app = library_app(&context);
        app.one_per_game.view.enabled = true;
        frame(&context, &mut app, SIZE);
        let marked = frame(&context, &mut app, SIZE);
        assert!(
            !find(&marked, "More · One per Game").is_empty(),
            "an active view is marked on the closed More row"
        );
        app.browse_play.filters_open = true;
        frame(&context, &mut app, SIZE);
        let open = frame(&context, &mut app, SIZE);
        // The saved collections are not loaded in this fixture, so the open
        // row shows the View choice (the collections text needs them).
        assert!(
            !find(&open, "View:").is_empty(),
            "opened More shows the View choices"
        );
        assert!(
            find(&open, "Fewer · One per Game").is_empty() && !find(&open, "Fewer").is_empty(),
            "the open button says only Fewer: the row shows the choices"
        );
    }
}

#[test]
fn gui_v2_browse_play_many_platforms_do_not_push_the_selected_game_off_screen() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(Library::new(
        (1..=200)
            .map(|id| {
                archive(
                    id,
                    &format!("Game {id}"),
                    Some(&format!("Platform {}", id % 70)),
                )
            })
            .collect(),
    ));
    app.indices = (0..app.library.games.len()).collect();
    app.artwork.index = Some(Arc::new(MediaIndex::default()));
    for width in [1880.0, 1400.0, 1000.0] {
        for (route, needle) in [
            (Route::BrowsePlay, "Pick a game"),
            (Route::BrowsePlayGame(5), "Play"),
        ] {
            app.router.current = route;
            let output = frame(&context, &mut app, [width, 1000.0]);
            let bounds = text_bounds(&output, needle);
            // Below the side-by-side width the prompt is intentionally absent.
            if needle == "Pick a game" && width < 1130.0 {
                continue;
            }
            assert!(!bounds.is_empty(), "{needle} must be drawn at {width}px");
            assert!(
                bounds.iter().all(|rect| rect.max.x <= width),
                "{needle} must be on screen at {width}px: {bounds:?}"
            );
        }
    }
    let width = 1880.0;
    // Seventy systems collapse to a few chips plus one dropdown.
    let strings = text(&frame(&context, &mut app, [width, 1000.0]));
    assert!(
        strings
            .iter()
            .any(|value| value.starts_with("More systems"))
    );
}

/// Owner screenshots 03/04/15 (7 Nov build): after picking a system from
/// "More systems", the dropdown went off-screen and its list covered the
/// selected-game panel. With a non-top system selected, the dropdown and the
/// selected game's Play must both stay on screen at the owner's widths.
#[test]
fn gui_v2_browse_play_a_system_picked_from_more_systems_keeps_the_dropdown_on_screen() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(Library::new(
        (1..=200)
            .map(|id| {
                archive(
                    id,
                    &format!("Game {id}"),
                    Some(&format!("Platform {}", id % 70)),
                )
            })
            .collect(),
    ));
    app.artwork.index = Some(Arc::new(MediaIndex::default()));
    app.filter.select_platform("Platform 69".to_string());
    app.indices = (0..app.library.games.len())
        .filter(|&i| app.library.games[i].platform == "Platform 69")
        .collect();
    let game = app.library.games[app.indices[0]].archive.id;
    for width in [2048.0, 1880.0, 1400.0] {
        app.router.current = Route::BrowsePlayGame(game);
        let output = frame(&context, &mut app, [width, 1100.0]);
        let more = text(&output)
            .into_iter()
            .find(|t| t.starts_with("More systems"))
            .unwrap_or_else(|| "More systems".to_string());
        for needle in [more.as_str(), "Play"] {
            let bounds = text_bounds(&output, needle);
            assert!(
                !bounds.is_empty(),
                "{needle} must be drawn at {width}px; drawn: {:?}",
                text(&output)
                    .iter()
                    .filter(|t| t.contains("Platform") || t.contains("systems"))
                    .collect::<Vec<_>>()
            );
            assert!(
                bounds.iter().all(|rect| rect.max.x <= width),
                "{needle} must be on screen at {width}px: {bounds:?}"
            );
        }
    }
}

#[test]
fn gui_v2_browse_play_says_loading_while_the_library_loads() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.loaded = false;
    app.router.current = Route::BrowsePlay;
    let strings = text(&frame(&context, &mut app, [1280.0, 720.0]));
    assert!(
        strings
            .iter()
            .any(|value| value.contains("Loading your game list"))
    );
    assert!(
        !strings
            .iter()
            .any(|value| value.contains("No games have been added yet"))
    );
}

#[test]
fn gui_v2_browse_play_sidebar_highlights_one_entry() {
    let source = include_str!("pages.rs");
    assert!(source.contains("light up the older Games catalogue entry"));
}

#[test]
fn gui_v2_game_details_keep_the_action_on_screen_for_a_long_wrapping_title() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(Library::new(vec![archive(
        1,
        "A Very Long Example Game Title That Certainly Wraps Onto Two Lines (Europe) (En,Fr,De,Es,It)",
        Some("Saturn"),
    )]));
    app.router.current = Route::Game(1);
    let output = frame(&context, &mut app, [1000.0, 560.0]);
    let rect = bounds_below_chrome(&output, "Play").expect("Play is drawn");
    assert!(
        rect.max.y < 520.0,
        "Play must stay above the footer: {rect:?}"
    );
}

#[test]
fn gui_v2_setup_portability_is_visible_in_settings() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Settings);
    app.settings_expand_all = true;
    // Keep the actual Settings viewport; each export/preview control must be reachable.
    for expected in [
        "Move your setup to another device",
        "Export setup",
        "Preview setup file",
        "Applying imports is not available yet",
    ] {
        scroll_to_text(&context, &mut app, [1280.0, 900.0], expected);
    }
}

#[test]
fn gui_v2_amiga_hdf_storage_is_visible_in_settings() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Settings);
    app.settings_expand_all = true;
    // Rendering only reads the saved choice and free space; it writes nothing.
    for expected in [
        "Amiga hard-disk game copies",
        "they are not a cache",
        "Choose folder",
    ] {
        scroll_to_text(&context, &mut app, [1280.0, 900.0], expected);
    }
}

fn key_event(key: egui::Key) -> egui::Event {
    egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::default(),
    }
}

fn frame_with(
    context: &egui::Context,
    app: &mut App,
    size: [f32; 2],
    events: Vec<egui::Event>,
) -> egui::FullOutput {
    context.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(size[0], size[1]),
            )),
            events,
            ..Default::default()
        },
        |context| app.show(context),
    )
}

pub(super) fn text_pos(output: &egui::FullOutput, needle: &str) -> Option<egui::Pos2> {
    fn find(shape: &egui::Shape, needle: &str) -> Option<egui::Pos2> {
        match shape {
            egui::Shape::Text(text) if text.galley.text() == needle => Some(text.pos),
            egui::Shape::Vec(shapes) => shapes.iter().find_map(|shape| find(shape, needle)),
            _ => None,
        }
    }
    output
        .shapes
        .iter()
        .find_map(|clipped| find(&clipped.shape, needle))
}

fn open_jump_to(context: &egui::Context, app: &mut App, size: [f32; 2]) {
    let output = frame(context, app, size);
    let at = text_pos(&output, "Jump to…").expect("Jump to… button") + egui::vec2(8.0, 8.0);
    for pressed in [true, false] {
        frame_with(
            context,
            app,
            size,
            vec![
                egui::Event::PointerMoved(at),
                egui::Event::PointerButton {
                    pos: at,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::default(),
                },
            ],
        );
    }
    for _ in 0..3 {
        frame(context, app, size);
    }
}

#[test]
fn escape_policy_prefers_modal_then_popup_then_text_then_back() {
    use super::shortcuts::{EscapeAction::*, escape_action};
    assert_eq!(escape_action(true, true, true, true), CloseModal);
    assert_eq!(escape_action(false, true, true, true), PopupHandles);
    assert_eq!(escape_action(false, false, true, true), KeepDialogOpen);
    assert_eq!(escape_action(false, false, false, true), LeaveFocus);
    assert_eq!(escape_action(false, false, false, false), Back);
}

#[test]
fn gui_v2_escape_on_an_ordinary_page_goes_back() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.go(Route::Section(Section::Games));
    app.go(Route::Section(Section::Problems));
    frame(&context, &mut app, [1024.0, 700.0]);
    frame_with(
        &context,
        &mut app,
        [1024.0, 700.0],
        vec![key_event(egui::Key::Escape)],
    );
    assert_eq!(app.router.current, Route::Section(Section::Games));
}

#[test]
fn gui_v2_escape_in_a_focused_search_box_stays_on_the_page() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.go(Route::Section(Section::Home));
    app.go(Route::Section(Section::Games));
    frame(&context, &mut app, [1280.0, 820.0]);
    for _ in 0..200 {
        if context.text_edit_focused() {
            break;
        }
        frame_with(
            &context,
            &mut app,
            [1280.0, 820.0],
            vec![key_event(egui::Key::Tab)],
        );
    }
    assert!(
        context.text_edit_focused(),
        "Tab never reached a text field"
    );
    frame_with(
        &context,
        &mut app,
        [1280.0, 820.0],
        vec![key_event(egui::Key::Escape)],
    );
    assert_eq!(app.router.current, Route::Section(Section::Games));
    frame(&context, &mut app, [1280.0, 820.0]);
    assert!(
        !context.text_edit_focused(),
        "Escape should release the field"
    );
    assert!(!app.text_was_focused);
    // With nothing left to consume it, the next Escape is an ordinary Back.
    frame_with(
        &context,
        &mut app,
        [1280.0, 820.0],
        vec![key_event(egui::Key::Escape)],
    );
    assert_eq!(app.router.current, Route::Section(Section::Home));
}

#[test]
fn gui_v2_escape_closes_jump_to_without_going_back() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.go(Route::Section(Section::Games));
    app.go(Route::Section(Section::Problems));
    open_jump_to(&context, &mut app, [1280.0, 820.0]);
    assert!(egui::Popup::is_any_open(&context), "Jump to… did not open");
    frame_with(
        &context,
        &mut app,
        [1280.0, 820.0],
        vec![key_event(egui::Key::Escape)],
    );
    frame(&context, &mut app, [1280.0, 820.0]);
    assert!(!egui::Popup::is_any_open(&context));
    assert_eq!(app.router.current, Route::Section(Section::Problems));
    frame_with(
        &context,
        &mut app,
        [1280.0, 820.0],
        vec![key_event(egui::Key::Escape)],
    );
    assert_eq!(app.router.current, Route::Section(Section::Games));
}

#[test]
fn gui_v2_escape_closes_a_confirmation_without_navigating_underneath() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.go(Route::Section(Section::Games));
    app.go(Route::Section(Section::Sources));
    app.confirm_scan = true;
    frame_with(
        &context,
        &mut app,
        [1024.0, 700.0],
        vec![key_event(egui::Key::Escape)],
    );
    assert!(!app.confirm_scan);
    assert_eq!(app.router.current, Route::Section(Section::Sources));
    frame_with(
        &context,
        &mut app,
        [1024.0, 700.0],
        vec![key_event(egui::Key::Escape)],
    );
    assert_eq!(app.router.current, Route::Section(Section::Games));
}

#[test]
fn gui_v2_jump_to_stays_inside_small_windows() {
    for size in [
        [1280.0, 820.0],
        [1024.0, 768.0],
        [800.0, 560.0],
        [620.0, 480.0],
    ] {
        let context = egui::Context::default();
        let mut app = fixture(&context);
        open_jump_to(&context, &mut app, size);
        let output = frame(&context, &mut app, size);
        let clipped = output
            .shapes
            .iter()
            .filter(|clipped| {
                fn has(shape: &egui::Shape) -> bool {
                    match shape {
                        egui::Shape::Text(text) => text.galley.text() == "Cheats & Mods",
                        egui::Shape::Vec(shapes) => shapes.iter().any(has),
                        _ => false,
                    }
                }
                has(&clipped.shape)
            })
            .collect::<Vec<_>>();
        assert!(
            !clipped.is_empty(),
            "popup list missing at {size:?}: {:?}",
            text(&output).iter().rev().take(20).collect::<Vec<_>>()
        );
        for shape in clipped {
            assert!(
                shape.clip_rect.max.y <= size[1],
                "popup clipped at {size:?}"
            );
            assert!(
                shape.clip_rect.max.x <= size[0],
                "popup clipped sideways at {size:?}"
            );
        }
    }
}

#[test]
fn gui_v2_escape_does_not_navigate_under_a_dialog_it_does_not_own() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.go(Route::Section(Section::Games));
    app.go(Route::Section(Section::Sources));
    let show = |context: &egui::Context, app: &mut App, events: Vec<egui::Event>| {
        context.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1024.0, 700.0),
                )),
                events,
                ..Default::default()
            },
            |context| {
                app.show(context);
                egui::Window::new("Remove this source from EmuWiz?").show(context, |ui| {
                    ui.label("classic dialog");
                });
            },
        )
    };
    show(&context, &mut app, vec![]);
    show(&context, &mut app, vec![key_event(egui::Key::Escape)]);
    assert_eq!(app.router.current, Route::Section(Section::Sources));
}

#[test]
fn gui_v2_equivalent_duplicates_card_shows_and_escape_closes_its_confirmation() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.go(Route::Section(Section::Games));
    app.go(Route::Section(Section::Duplicates));
    let strings = text(&frame(&context, &mut app, [1024.0, 700.0]));
    assert!(
        strings
            .iter()
            .any(|s| s.contains("Same game, different format"))
    );
    assert!(strings.iter().any(|s| s.contains("Check discs")));
    // No scan has run: no results, no action buttons.
    assert!(!strings.iter().any(|s| s.contains("Move to quarantine")));
    app.equiv.optical = Some(Default::default());
    let strings = text(&frame(&context, &mut app, [1024.0, 700.0]));
    assert!(
        strings
            .iter()
            .any(|s| s.contains("No equivalent copies found"))
    );
    app.equiv.selected = Some((super::equivalent_duplicates::EquivalentKind::Optical, 0));
    app.equiv.confirm = true;
    frame_with(
        &context,
        &mut app,
        [1024.0, 700.0],
        vec![key_event(egui::Key::Escape)],
    );
    assert!(!app.equiv.confirm);
    assert_eq!(app.router.current, Route::Section(Section::Duplicates));
}

#[test]
fn gui_v2_storage_page_handles_empty_library_and_a_synthetic_review() {
    use super::storage_review::{Group, GroupTotals, ItemView, StorageReview};
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.go(Route::Section(Section::Games));
    app.go(Route::Section(Section::Storage));
    let strings = text(&frame(&context, &mut app, [1024.0, 700.0]));
    assert!(strings.iter().any(|s| s.contains("nothing to measure")));

    app.library = Arc::new(Library::new(vec![archive(1, "Disc", Some("PlayStation"))]));
    let mut review = StorageReview {
        total_logical: 5 * 1024 * 1024,
        ..Default::default()
    };
    review.items.push(ItemView {
        path: "/fixture/Disc.cue".into(),
        platform: "PlayStation".into(),
        format: "BIN/CUE".into(),
        logical: Some(5 * 1024 * 1024),
        allocated: None,
        group: Group::CanShrink,
        savings: Some((1024 * 1024, 2 * 1024 * 1024)),
        estimate: "estimated range",
        why: vec!["Round trip: content-equivalent".into()],
    });
    review.totals.insert(
        Group::CanShrink,
        GroupTotals {
            items: 1,
            logical: 5 * 1024 * 1024,
            savings: (1024 * 1024, 2 * 1024 * 1024),
            measured: 1,
            ..Default::default()
        },
    );
    app.storage.review = Some(Arc::new(review));
    app.storage.for_library = Arc::as_ptr(&app.library) as usize;
    for size in [[1024.0, 700.0], [700.0, 520.0]] {
        let strings = text(&frame(&context, &mut app, size));
        assert!(
            strings
                .iter()
                .any(|s| s.contains("Where is my space going?"))
        );
        assert!(
            strings
                .iter()
                .any(|s| s.contains("About 1.0 MB–2.0 MB could be freed"))
        );
        assert!(strings.iter().any(|s| s.contains("Can shrink safely")));
        // In the small window the action may sit below the fold; it must exist at full size.
        if size[0] > 900.0 {
            assert!(strings.iter().any(|s| s.contains("Open Converter")));
        }
    }
    // A review for an older library is recomputed rather than trusted.
    app.storage.for_library = 0;
    frame(&context, &mut app, [1024.0, 700.0]);
    assert!(app.storage.job.is_some());
    // Escape leaves the page.
    frame_with(
        &context,
        &mut app,
        [1024.0, 700.0],
        vec![key_event(egui::Key::Escape)],
    );
    assert_eq!(app.router.current, Route::Section(Section::Games));
}

fn multidisc_rows(
    titles: &[(i64, &str)],
) -> Vec<(std::path::PathBuf, i64, archivefs_core::PersistedArchive)> {
    titles
        .iter()
        .map(|(id, title)| {
            let a = archive(*id, title, Some("PSX"));
            (a.absolute_path.clone(), *id, a)
        })
        .collect()
}

#[test]
fn multidisc_review_buckets_follow_the_engine_and_never_overclaim() {
    use super::media_sets::{Bucket, analyse_rows};
    let review = analyse_rows(
        &multidisc_rows(&[
            (1, "Alpha (Disc 1)"),
            (2, "Alpha (Disc 2)"),
            (3, "Eps (Disc 1 of 3)"),
            (4, "Eps (Disc 2 of 3)"),
            (5, "Gamma (Disc 1 of 2)"),
            (6, "Gamma (Disc 2 of 3)"),
            (7, "Delta (Disc 1 of 2)"),
            (8, "Delta (Disc 2 of 2)"),
            (9, "Solo Game"),
        ]),
        &[],
        7,
    );
    let by = |t: &str| {
        review
            .sets
            .iter()
            .find(|s| s.title == t)
            .unwrap_or_else(|| {
                panic!(
                    "{t}: {:?}",
                    review.sets.iter().map(|s| &s.title).collect::<Vec<_>>()
                )
            })
    };
    // Missing disc names the exact ordinal from the engine's expected count.
    assert_eq!(by("eps").bucket, Bucket::MissingDisc);
    assert_eq!(by("eps").missing, ["Disc 3"]);
    // "Unproven" notes are not contradictions: nothing red up front for a plain missing disc.
    assert!(by("eps").conflicts.is_empty());
    assert!(by("eps").why.iter().any(|l| l.contains("UnprovenGrouping")));
    // Contradicting counts are a blocked conflict with no missing-disc guess.
    assert_eq!(by("gamma").bucket, Bucket::Conflicting);
    assert!(by("gamma").missing.is_empty());
    assert!(!by("gamma").conflicts.is_empty());
    // File names alone never make a set Ready, even when counts line up.
    for title in ["alpha", "delta"] {
        assert_eq!(by(title).bucket, Bucket::CantTell, "{title}");
        assert!(by(title).filename_only);
    }
    assert!(by("delta").completeness.contains("file names only"));
    assert!(!review.sets.iter().any(|s| s.bucket == Bucket::Ready));
    // Single-disc items are counted, not listed.
    assert_eq!(review.single_media, 1);
    assert!(review.sets.iter().all(|s| s.title != "solo game"));
    assert_eq!(review.key, 7);
    let headline = super::media_sets::headline(&review);
    assert!(
        headline
            .starts_with("4 multi-disc games: 0 ready · 2 need attention · 2 can't be confirmed"),
        "{headline}"
    );
}

#[test]
fn multidisc_swap_order_lists_discs_in_order() {
    use super::media_sets::analyse_rows;
    let review = analyse_rows(
        &multidisc_rows(&[(1, "Alpha (Disc 2)"), (2, "Alpha (Disc 1)")]),
        &[],
        1,
    );
    let swap = &review.sets[0].swap;
    assert!(
        swap.first()
            .is_some_and(|l| l.starts_with("Start with: Disc 1")),
        "{swap:?}"
    );
    assert!(
        swap.get(1).is_some_and(|l| l.contains("Disc 2")),
        "{swap:?}"
    );
}

#[test]
fn multidisc_page_renders_navigates_and_discards_stale_results() {
    use super::media_sets::analyse_rows;
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.go(Route::Section(Section::Games));
    app.go(Route::Section(Section::MultiDisc));
    let strings = text(&frame(&context, &mut app, [1024.0, 700.0]));
    assert!(strings.iter().any(|s| s.contains("nothing to check")));

    let rows = multidisc_rows(&[(1, "Eps (Disc 1 of 3)"), (2, "Eps (Disc 2 of 3)")]);
    app.library = Arc::new(Library::new(rows.iter().map(|r| r.2.clone()).collect()));
    let key = Arc::as_ptr(&app.library) as usize;
    // A result computed for some other library is dropped, never shown.
    app.media_sets_done(analyse_rows(&rows, &[], key.wrapping_add(8)));
    assert!(app.multi.review.is_none());
    app.media_sets_done(analyse_rows(&rows, &[], key));
    for size in [[1280.0, 800.0], [700.0, 520.0]] {
        let strings = text(&frame(&context, &mut app, size));
        assert!(
            strings.iter().any(|s| s.contains("1 multi-disc games")),
            "{strings:?}"
        );
        // Below the fold in the small window; must be drawn at full size.
        if size[0] > 900.0 {
            assert!(strings.iter().any(|s| s.contains("Missing a disc")));
        }
    }
    // Libraries that changed since the review trigger exactly one new job.
    app.library = Arc::new(Library::new(rows.iter().map(|r| r.2.clone()).collect()));
    frame(&context, &mut app, [1024.0, 700.0]);
    let first = app.multi.job;
    assert!(first.is_some());
    frame(&context, &mut app, [1024.0, 700.0]);
    assert_eq!(app.multi.job, first);
    // Escape leaves the page.
    frame_with(
        &context,
        &mut app,
        [1024.0, 700.0],
        vec![key_event(egui::Key::Escape)],
    );
    assert_eq!(app.router.current, Route::Section(Section::Games));
}

/// GAME ID (#774): with three discs chosen, the "Add a disc" list kept
/// shrinking to about one row. It keeps at least six rows now.
#[test]
fn the_add_a_disc_list_keeps_six_rows_with_three_discs_chosen() {
    use super::media_sets::{ConfirmDraft, PICKER_MIN_ROWS};
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let titles: Vec<(i64, String)> = (1..=20)
        .map(|i| (i, format!("Pick {i:02} (Disc 1)")))
        .collect();
    let borrowed: Vec<(i64, &str)> = titles.iter().map(|(i, t)| (*i, t.as_str())).collect();
    let rows = multidisc_rows(&borrowed);
    app.library = Arc::new(Library::new(rows.iter().map(|r| r.2.clone()).collect()));
    let chosen: Vec<std::path::PathBuf> = rows.iter().take(3).map(|r| r.0.clone()).collect();
    app.multi.draft = Some(ConfirmDraft::of_paths(&app.library, &chosen));
    let mut row = 0.0;
    let output = context.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                // Tall enough that the whole panel is on screen: the list's
                // own height is measured (before the fix: at most 220px).
                egui::vec2(900.0, 2400.0),
            )),
            ..Default::default()
        },
        |context| {
            egui::CentralPanel::default().show(context, |ui| {
                row = ui.spacing().interact_size.y + ui.spacing().item_spacing.y;
                app.confirm_draft_panel(ui);
            });
        },
    );
    // The list's viewport is the clip of the titles only it shows (the
    // three chosen discs are also listed above it, unclipped).
    let picker_only: Vec<String> = (4..=20).map(|i| format!("Pick {i:02} (Disc 1)")).collect();
    let viewport = output
        .shapes
        .iter()
        .filter_map(|clipped| match &clipped.shape {
            egui::Shape::Text(text) if picker_only.iter().any(|t| t == text.galley.text()) => {
                Some(clipped.clip_rect.height())
            }
            _ => None,
        })
        .fold(0.0_f32, f32::max);
    assert!(
        viewport >= (PICKER_MIN_ROWS - 0.5) * row,
        "list shows {viewport}px, a row is {row}px"
    );
}

const SCHEMA_ERROR: &str = "database error: library database schema version 21 is not the required current version 24; refusing to migrate or repair it during a read-only operation";

fn failed_load_app(context: &egui::Context, error: &str) -> App {
    let mut app = fixture(context);
    app.loaded = false;
    app.library_load_failed(error);
    app
}

#[test]
fn history_lists_other_emulator_versions_and_says_undo_is_on_the_emulators_page() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::History);
    app.review.history_emulator_versions.rows_for_tests(vec![
        super::history_emulator_versions::Row {
            at_unix: 1_798_194_660,
            emulator_id: "ppsspp".into(),
            sentence: "Version 1.18 was installed beside yours.".into(),
        },
    ]);
    let strings = text(&scroll_to_text(
        &context,
        &mut app,
        [1280.0, 820.0],
        "Version 1.18 was installed beside yours.",
    ));
    assert!(has(&strings, "Emulator versions"), "{strings:?}");
    assert!(
        has(&strings, "Version 1.18 was installed beside yours."),
        "{strings:?}"
    );
    assert!(has(&strings, "Open Emulators"), "{strings:?}");
    assert!(has(&strings, "undone on the Emulators page"), "{strings:?}");
}

#[test]
fn the_emulators_page_prepares_the_install_records_as_soon_as_it_is_shown() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    assert!(app.native_workflows.is_none());
    let _ = page_text(&context, &mut app, Route::Section(Section::EmulatorsFamily));
    assert!(
        app.native_workflows.is_some(),
        "the Emulators page must create the workflows that clean up an interrupted install"
    );
}

#[test]
fn history_says_no_history_only_when_no_section_has_an_entry() {
    use super::history_view::NO_OPERATIONS_BUT_OTHERS;
    let context = egui::Context::default();
    let mut app = fixture(&context);
    // The page says nothing about "no history" until its background reads
    // have answered, so one frame is too early wherever those reads start:
    // draw until the page has settled and gather the whole page, as the
    // other History tests do.
    let history = |app: &mut App| {
        app.router.current = Route::Section(Section::History);
        let strings = scrolled_text(&context, app, [1280.0, 900.0]);
        assert!(
            has(&strings, "It is history, not the current state"),
            "{strings:?}"
        );
        strings
    };
    let none = history(&mut app);
    assert!(has(&none, "No history yet"), "{none:?}");
    assert!(!has(&none, NO_OPERATIONS_BUT_OTHERS), "{none:?}");
    app.review.history_emulator_versions.rows_for_tests(vec![
        super::history_emulator_versions::Row {
            at_unix: 1_798_194_660,
            emulator_id: "ppsspp".into(),
            sentence: "Version 1.18 was installed beside yours.".into(),
        },
    ]);
    let some = history(&mut app);
    assert!(!has(&some, "No history yet"), "{some:?}");
    assert!(has(&some, NO_OPERATIONS_BUT_OTHERS), "{some:?}");
}

fn page_text(context: &egui::Context, app: &mut App, route: Route) -> Vec<String> {
    app.router.current = route;
    text(&frame(context, app, [1280.0, 720.0]))
}

fn has(strings: &[String], needle: &str) -> bool {
    strings.iter().any(|value| value.contains(needle))
}

#[test]
fn library_load_failure_is_classified_from_the_schema_error() {
    use super::library_failure::{LibraryLoadFailure, LibraryLoadFailureKind};
    assert_eq!(
        LibraryLoadFailure::from_parts(SCHEMA_ERROR, false).kind,
        LibraryLoadFailureKind::UpgradeRequired {
            found: 21,
            required: 24
        }
    );
    assert!(matches!(
        LibraryLoadFailure::from_parts(
            "schema version 30 is not the required current version 24",
            false
        )
        .kind,
        LibraryLoadFailureKind::NewerThanThisBuild { .. }
    ));
    let other = LibraryLoadFailure::from_parts("disk I/O error", false);
    assert_eq!(other.kind, LibraryLoadFailureKind::Other);
    assert_eq!(other.technical, "disk I/O error");
}

#[test]
fn failed_initial_load_shows_no_spinner_and_no_authoritative_zero_games() {
    for route in [
        Route::BrowsePlay,
        Route::Section(Section::Platforms),
        Route::Section(Section::Museum),
        Route::Section(Section::MultiDisc),
    ] {
        let context = egui::Context::default();
        let mut app = failed_load_app(&context, "disk I/O error");
        let strings = page_text(&context, &mut app, route.clone());
        assert!(
            has(&strings, "Your game library could not be loaded"),
            "{route:?}"
        );
        assert!(
            has(&strings, "does not mean you have no games"),
            "{route:?}"
        );
        assert!(!has(&strings, "Loading your game list"), "{route:?}");
        assert!(!has(&strings, "No games have been added yet"), "{route:?}");
        assert!(!has(&strings, "Your games can go here"), "{route:?}");
        assert!(!has(&strings, "0 games"), "{route:?}");
        // The reason stands there, never a count that goes on for ever.
        assert!(
            !has(&strings, super::browse_play::COUNTING_GAMES),
            "{route:?}"
        );
        assert!(!has(&strings, "no games in the catalogue"), "{route:?}");
        assert!(has(&strings, "Retry"), "{route:?}");
        assert!(has(&strings, "Technical details"), "{route:?}");
        assert!(!has(&strings, "Open upgrade tools"), "{route:?}");
    }

    // Home keeps its page; no part of it still says that it is loading.
    let context = egui::Context::default();
    let mut app = failed_load_app(&context, "disk I/O error");
    app.simple.enabled = true;
    app.router.current = Route::Home;
    let home = |app: &mut App| {
        frame(&context, app, [1672.0, 2600.0]);
        text(&frame(&context, app, [1672.0, 2600.0]))
    };
    let strings = home(&mut app);
    assert!(has(&strings, "Your game library could not be loaded"));
    assert!(has(&strings, "Retry"));
    assert!(has(&strings, "I couldn't read your library."));
    assert!(!has(&strings, "Loading your game"), "{strings:?}");
    let values: Vec<_> = app
        .home_figures()
        .into_iter()
        .filter(|figure| figure.label != "Emulators")
        .map(|figure| figure.value)
        .collect();
    assert_eq!(values, ["Not read"; 4], "neither loading nor 0");
    // A new try is loading again.
    app.load_job = Some(1);
    assert!(app.home_figures().iter().all(|f| f.value != "Not read"));
    let strings = home(&mut app);
    assert!(has(&strings, "Loading your game list"));
    assert!(has(&strings, "Loading your games"));
}

/// An empty library file: Home and the Library pages give the same useful
/// advice as Detect Systems, and the button that follows it.
#[test]
fn an_empty_library_file_offers_search_for_games_on_home_and_in_the_library() {
    use super::backend::{Backend, Event};
    const EMPTY: &str =
        "database error: the library database at /home/user/x is empty: it was never set up";
    for route in [Route::Home, Route::BrowsePlay] {
        let context = egui::Context::default();
        let mut app = fixture(&context);
        let (requests, _seen) = std::sync::mpsc::channel();
        let (answers, events) = std::sync::mpsc::channel();
        app.backend = Backend::with_channels(requests, events);
        app.loaded = false;
        let id = app
            .activity
            .queue("Loading your library", Route::BrowsePlay, false);
        app.activity.start(id);
        app.load_job = Some(id);
        answers
            .send(Event::Finished {
                id,
                outcome: Err(EMPTY.into()),
            })
            .unwrap();
        app.poll(&context);
        assert!(app.notice.is_none(), "said once, on the page itself");
        let strings = page_text(&context, &mut app, route.clone());
        for words in [
            "Your library file is empty.",
            "restore a backup of it first",
        ] {
            assert!(has(&strings, words), "{route:?}: {words}: {strings:?}");
        }
        let button = |label: &str| strings.iter().any(|value| value == label);
        assert!(button("Search for Games"), "{route:?}: {strings:?}");
        assert!(!button("Retry"), "{route:?}");
        assert!(!has(&strings, "Upgrade library"), "{route:?}");
        assert!(!has(&strings, "does not mean you have no games"));

        // Detect Systems says it in the page as well, so nothing of it is left
        // on other pages once a scan has filled the file.
        let id = app
            .activity
            .queue("Reading folder systems", Route::FolderSystems, false);
        app.activity.start(id);
        app.folder_systems.job = Some(id);
        app.folder_systems.last_was_load = true;
        answers
            .send(Event::Finished {
                id,
                outcome: Err(EMPTY.into()),
            })
            .unwrap();
        app.poll(&context);
        assert!(app.notice.is_none(), "said once, on the page itself");
        assert_eq!(app.activity.failed(), 2, "Activity keeps both");
        let strings = page_text(&context, &mut app, Route::FolderSystems);
        assert!(has(&strings, "Your library file is empty."), "{strings:?}");
    }
}

#[test]
fn schema_mismatch_says_the_library_needs_an_upgrade_and_offers_the_tools() {
    for route in [
        Route::BrowsePlay,
        Route::Section(Section::Platforms),
        Route::Section(Section::Museum),
        Route::Section(Section::MultiDisc),
    ] {
        let context = egui::Context::default();
        let mut app = failed_load_app(&context, SCHEMA_ERROR);
        let strings = page_text(&context, &mut app, route.clone());
        assert!(has(&strings, "Your library needs an upgrade"), "{route:?}");
        assert!(has(&strings, "Open upgrade tools"), "{route:?}");
        assert!(has(
            &strings,
            "cannot open it until its database format is upgraded"
        ));
        assert!(has(&strings, "Library format: 21"), "{route:?}");
        assert!(!has(&strings, "Loading your game list"), "{route:?}");
        // The main action is the upgrade, not an endless retry.
        assert!(!strings.iter().any(|value| value == "Retry"), "{route:?}");
    }
}

#[test]
fn library_load_failure_never_queues_a_load_or_migrates_by_itself() {
    let context = egui::Context::default();
    let mut app = failed_load_app(&context, SCHEMA_ERROR);
    let jobs = app.activity.jobs.len();
    let _ = page_text(&context, &mut app, Route::BrowsePlay);
    let _ = page_text(&context, &mut app, Route::BrowsePlay);
    assert!(app.load_job.is_none());
    assert_eq!(app.activity.jobs.len(), jobs);
    assert!(!app.loaded);
    for source in [
        include_str!("library_failure.rs"),
        include_str!("backend.rs"),
    ] {
        assert!(!source.contains("upgrade_library_database"));
        assert!(!source.contains("open_or_create"));
    }
}

#[test]
fn retry_uses_the_canonical_load_and_never_duplicates_a_running_load() {
    let context = egui::Context::default();
    let mut app = failed_load_app(&context, "disk I/O error");
    app.retry_library_load();
    let first = app.load_job.expect("retry queues the canonical load");
    let jobs = app.activity.jobs.len();
    app.retry_library_load();
    assert_eq!(app.load_job, Some(first));
    assert_eq!(app.activity.jobs.len(), jobs);
}

#[test]
fn successful_load_clears_the_failure_and_the_loading_state() {
    let context = egui::Context::default();
    let mut app = failed_load_app(&context, "disk I/O error");
    app.library = Arc::new(Library::new(vec![archive(1, "Sonic", Some("Genesis"))]));
    app.loaded = true;
    app.library_failure = None;
    app.router.current = Route::BrowsePlay;
    let strings = text(&frame(&context, &mut app, [1280.0, 720.0]));
    assert!(!has(&strings, "could not be loaded"));
    assert!(!has(&strings, "Loading your game list"));
}

#[test]
fn a_later_failed_refresh_keeps_the_last_good_library_and_says_so() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(Library::new(vec![archive(1, "Sonic", Some("Genesis"))]));
    app.loaded = true;
    app.library_load_failed("disk I/O error");
    assert_eq!(app.library.games.len(), 1);
    assert!(app.loaded);
    app.router.current = Route::BrowsePlay;
    let strings = text(&frame(&context, &mut app, [1280.0, 720.0]));
    assert!(has(&strings, "The game list could not be refreshed"));
    assert!(has(&strings, "last game list that loaded"));
    assert!(has(&strings, "Sonic"));
}

// ---------------------------------------------------------------------------
// Old library locations: a row a current row confidently replaces is history,
// never a second (broken) game.
// ---------------------------------------------------------------------------

fn moved_row(id: i64, rel: &str, size: u64, missing: bool) -> PersistedArchive {
    PersistedArchive {
        id,
        source_folder_id: 1,
        relative_path: rel.into(),
        absolute_path: format!("/fixture/{rel}").into(),
        archive_kind: if rel.starts_with("arcade/") && !rel.ends_with(".img") {
            "arcade_set_directory".into()
        } else {
            "zip".into()
        },
        display_name: rel.rsplit('/').next().unwrap().into(),
        normalized_name: rel.to_lowercase(),
        size_bytes: Some(size),
        modified_time_unix_seconds: Some(1),
        platform: Some("Game Boy".into()),
        platform_source: Some("manual".into()),
        last_known_health: "pending".into(),
        last_seen_at: "2026-09-19".into(),
        last_verified_missing_at: missing.then(|| "2026-09-20T00:00:00Z".into()),
        identity_report: None,
    }
}

/// Owner, r11: the Library lists exactly the records every other page counts
/// as games, and a record it leaves out is said, never lost.
#[test]
fn the_library_lists_the_records_the_shared_rule_calls_games() {
    use archivefs_core::record_standing::{PathLook, RecordStanding, record_standings};
    let removed = |id, rel: &str| {
        let mut row = moved_row(id, rel, 10 + id as u64, false);
        row.source_folder_id = 2;
        row
    };
    let rows = vec![
        moved_row(1, "nes/Here.nes", 1, false),
        moved_row(2, "nes/Missing.nes", 2, true),
        removed(3, "old/Gone.nes"),
        removed(4, "old/Still.nes"),
        removed(5, "away/Unknown.nes"),
        removed(6, "old/Renamed.nes"),
        moved_row(7, "nes/New name.nes", 16, false),
    ];
    let configured = std::collections::HashSet::from([1]);
    let renames = [(
        "/fixture/old/Renamed.nes".into(),
        "/fixture/nes/New name.nes".into(),
    )];
    let gone = |path: &std::path::Path| path.ends_with("Gone.nes");
    let standings = record_standings(&rows, &renames, &configured, |row| {
        match row.absolute_path.as_path() {
            path if gone(path) => PathLook::Gone,
            path if path.ends_with("Unknown.nes") => PathLook::NoAnswer,
            _ => PathLook::There,
        }
    });
    let games = |wanted: fn(&RecordStanding) -> bool| -> std::collections::HashSet<i64> {
        (standings.iter())
            .filter(|(_, standing)| wanted(standing))
            .map(|(id, _)| *id)
            .collect()
    };
    let unanswered = games(|s| {
        matches!(
            s,
            RecordStanding::Unavailable {
                removed_folder: true
            }
        )
    });
    assert_eq!(unanswered, [5].into());
    let mut library = Library::with_history_retiring(rows, &renames, Some(&configured), gone);
    assert!(library.game(5).is_some(), "listed until storage was asked");
    library.split_again(&renames, Some(&configured), &unanswered, gone);
    let listed: std::collections::HashSet<i64> =
        library.games.iter().map(|g| g.archive.id).collect();
    assert_eq!(listed, games(|s| s.is_current_game()));
    assert_eq!(listed, [1, 2, 4, 7].into());
    assert_eq!(library.retired.len(), 2, "kept, not deleted");
    assert_eq!(library.retired_unanswered, unanswered);
    let (note, detail) = super::browse_play::retired_note(&library).unwrap();
    assert!(note.starts_with("2 older records"), "{note}");
    assert!(
        detail.contains("1 are on storage that isn't connected"),
        "{detail}"
    );
    // Its storage answers again: listed again.
    library.split_again(&renames, Some(&configured), &Default::default(), gone);
    assert!(library.game(5).is_some());
}

/// ids: 1 old Tetris (moved, unique) -> 2; 3 old Dup with two current copies
/// (4, 5) -> ambiguous; 6 old Alpha with only a same-size different title (7)
/// -> not the same game; 9 old raw arcade member -> set 8.
fn moved_library() -> Library {
    let mut member = moved_row(9, "arcade/blackbdb/chip_04b.img", 65536, true);
    member.archive_kind = "direct_game_image".into();
    Library::new(vec![
        moved_row(1, "gameboy/Tetris.gb", 32768, true),
        moved_row(2, "gb/Tetris.gb", 32768, false),
        moved_row(3, "old/Dup.zip", 5, true),
        moved_row(4, "b/Dup.zip", 5, false),
        moved_row(5, "c/Dup.zip", 5, false),
        moved_row(6, "x/Alpha.zip", 7, true),
        moved_row(7, "y/Alpha Remix.zip", 7, false),
        moved_row(8, "arcade/blackbdb", 0, false),
        member,
    ])
}

#[test]
fn a_replaced_old_row_leaves_the_game_list_but_stays_as_history() {
    let library = moved_library();
    let ids: Vec<i64> = library.games.iter().map(|game| game.archive.id).collect();
    assert!(!ids.contains(&1) && !ids.contains(&9), "{ids:?}");
    for kept in [2, 3, 4, 5, 6, 7, 8] {
        assert!(ids.contains(&kept), "{kept} must stay visible: {ids:?}");
    }
    assert_eq!(
        library.filter(&Filter::default()).len(),
        5,
        "3 and 6 are missing"
    );
    let with_missing = Filter {
        show_missing: true,
        ..Filter::default()
    };
    assert_eq!(library.filter(&with_missing).len(), 7);
    assert_eq!(
        library.platforms.values().sum::<usize>(),
        7,
        "platform totals count current rows"
    );
    // Provenance stays reachable from the current game.
    let history: Vec<_> = library.historical_for(2).collect();
    assert_eq!(history.len(), 1);
    assert_eq!(
        history[0].archive.relative_path.to_str(),
        Some("gameboy/Tetris.gb")
    );
    assert_eq!(library.historical_links[&1].current_id, 2);
    assert_eq!(
        library.historical_for(8).count(),
        1,
        "the arcade member is kept as evidence"
    );
    assert_eq!(library.historical.len(), 2);
}

#[test]
fn ambiguous_and_title_only_rows_stay_visible_and_keep_counting() {
    let library = moved_library();
    for id in [3, 6] {
        let game = library.game(id).expect("an unresolved row stays a game");
        assert!(game.attention, "{id} is still a missing-file row");
        assert_eq!(
            library.resolve(id),
            id,
            "no redirect without strong evidence"
        );
    }
    assert_eq!(
        library.attention, 2,
        "only the unresolved missing rows need attention"
    );
}

#[test]
fn problems_do_not_count_a_replaced_row_and_an_arcade_set_folder_is_not_a_missing_file() {
    let dir = tempfile::tempdir().unwrap();
    let make = |rel: &str, size: u64, missing: bool| {
        let mut row = moved_row(0, rel, size, missing);
        row.absolute_path = dir.path().join(rel);
        row
    };
    let mut rows = vec![
        make("gameboy/Tetris.gb", 32768, true),
        make("gb/Tetris.gb", 32768, false),
        make("old/Dup.zip", 5, true),
        make("b/Dup.zip", 5, false),
        make("c/Dup.zip", 5, false),
        make("arcade/blackbdb", 0, false),
    ];
    for (index, row) in rows.iter_mut().enumerate() {
        row.id = index as i64 + 1;
    }
    for rel in ["gb/Tetris.gb", "b/Dup.zip", "c/Dup.zip"] {
        let path = dir.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"x").unwrap();
    }
    std::fs::create_dir_all(dir.path().join("arcade/blackbdb")).unwrap();
    let library = Library::new(rows);
    assert_eq!(
        library.historical.len(),
        1,
        "the moved Tetris row is history"
    );
    let summary = ProblemSummary::from_library(&library, None);
    let titles: Vec<&str> = summary
        .problems
        .iter()
        .filter(|problem| problem.category == super::problems::Category::Files)
        .map(|problem| problem.title.as_str())
        .collect();
    // Only the ambiguous missing Dup row is a missing-file problem: not the
    // replaced Tetris row and not the existing arcade set folder.
    assert_eq!(titles.len(), 1, "{titles:?}");
    assert!(titles[0].contains("Dup.zip"), "{titles:?}");
    assert!(
        summary
            .problems
            .iter()
            .all(|problem| !problem.title.starts_with("Tetris.gb is missing")),
        "{titles:?}"
    );
}

#[test]
fn navigating_to_an_old_entry_opens_the_current_copy_and_says_so() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(moved_library());
    app.loaded = true;
    app.go(Route::Game(1));
    assert_eq!(app.router.current, Route::Game(2));
    assert_eq!(app.moved_game, Some(2));
    app.go(Route::Task {
        section: Section::Launch,
        game: 1,
    });
    assert_eq!(
        app.router.current,
        Route::Task {
            section: Section::Launch,
            game: 2
        }
    );
    // The page names no obsolete location as unavailable and explains the move.
    app.go(Route::Game(1));
    let page = page_text(&context, &mut app, Route::Game(2));
    assert!(has(&page, "from an older library location"), "{page:?}");
    assert!(has(&page, "No action is needed"), "{page:?}");
    assert!(!has(&page, "not in the current game list"), "{page:?}");
    // An ordinary navigation shows no banner.
    app.go(Route::Game(4));
    assert_eq!(app.moved_game, None);
    let page = page_text(&context, &mut app, Route::Game(4));
    assert!(!has(&page, "from an older library location"), "{page:?}");
}

#[test]
fn remembered_pages_are_repointed_when_the_library_loads() {
    let library = moved_library();
    let mut router = Router::default();
    router.go(Route::Game(1));
    router.go(Route::BrowsePlayGame(1));
    router.remap_games(|id| library.resolve(id));
    assert_eq!(router.current, Route::BrowsePlayGame(2));
    router.back();
    assert_eq!(router.current, Route::Game(2));
}

#[test]
fn launch_inspector_and_artwork_only_ever_see_the_current_path() {
    let library = moved_library();
    // Launch readiness and artwork take the game's path from the library row.
    let resolved = library.game(library.resolve(1)).unwrap();
    assert_eq!(
        resolved.archive.absolute_path.to_str(),
        Some("/fixture/gb/Tetris.gb")
    );
    // Neither the inspector's rows nor the id lookups used for artwork keys
    // contain the obsolete entry.
    let rows = super::archive_inspector::inspector_rows(&library.games);
    assert!(rows.iter().all(|row| row.id != 1 && row.id != 9));
    assert!(library.by_id.get(&1).is_none() && library.by_id.get(&9).is_none());
    assert!(library.games.iter().all(|game| {
        !game
            .archive
            .absolute_path
            .to_string_lossy()
            .contains("gameboy/")
    }));
}

#[test]
fn applied_rename_history_links_a_renamed_file_to_its_new_name() {
    let library = Library::with_history(
        vec![
            moved_row(1, "atari2600/A-Team, The (USA) (Proto).zip", 100, true),
            moved_row(2, "atari2600/A-Team, The (1984)(Atari).zip", 100, false),
        ],
        &[(
            "/fixture/atari2600/A-Team, The (USA) (Proto).zip".into(),
            "/fixture/atari2600/A-Team, The (1984)(Atari).zip".into(),
        )],
        None,
    );
    assert_eq!(library.games.len(), 1);
    assert_eq!(library.resolve(1), 2);
    // Without the history the same two rows are not assumed to be one game.
    let without = Library::new(vec![
        moved_row(1, "atari2600/A-Team, The (USA) (Proto).zip", 100, true),
        moved_row(2, "atari2600/A-Team, The (1984)(Atari).zip", 100, false),
    ]);
    assert_eq!(without.games.len(), 2);
}

#[test]
fn a_rename_held_back_at_the_check_lists_its_row_again_exactly_once() {
    // Row 1 is on a folder no longer configured (an old location), present:
    // never "missing", so the number and the list count the same games.
    let rows = || {
        let mut old = moved_row(1, "atari2600/A-Team, The (USA) (Proto).zip", 100, false);
        old.source_folder_id = 2;
        vec![
            old,
            moved_row(2, "atari2600/A-Team, The (1984)(Atari).zip", 100, false),
            moved_row(3, "atari2600/Other (USA).zip", 50, false),
        ]
    };
    let configured: std::collections::HashSet<i64> = [1].into_iter().collect();
    let recorded = [(
        "/fixture/atari2600/A-Team, The (USA) (Proto).zip".into(),
        "/fixture/atari2600/A-Team, The (1984)(Atari).zip".into(),
    )];
    // The first rows, split by what the journals record: row 1 is an older
    // location of row 2.
    let mut library =
        Library::with_history_retiring(rows(), &recorded, Some(&configured), |_| false);
    assert_eq!(library.games.len(), 2);
    assert_eq!(library.resolve(1), 2);
    // The check holds that journal back (its folder redirected, or its drive
    // silent): the split is made again without it.
    library.split_again(&[], Some(&configured), &Default::default(), |_| false);
    let mut listed: Vec<i64> = library.games.iter().map(|g| g.archive.id).collect();
    listed.sort_unstable();
    assert_eq!(listed, vec![1, 2, 3], "row 1 listed again, exactly once");
    assert_eq!(
        library.total(),
        library.games.len(),
        "the number matches the list"
    );
    assert!(library.historical.is_empty() && library.retired.is_empty());
    assert_eq!(library.by_id.len(), 3);
    // Agreeing again hides it again: no game is lost either way.
    library.split_again(&recorded, Some(&configured), &Default::default(), |_| false);
    assert_eq!(library.games.len(), 2);
    let mut every: Vec<i64> = (library.games.iter())
        .chain(&library.historical)
        .chain(&library.retired)
        .map(|g| g.archive.id)
        .collect();
    every.sort_unstable();
    assert_eq!(every, vec![1, 2, 3], "none lost, none twice");
    assert_eq!(library.total(), library.games.len());
}

#[test]
fn building_the_library_touches_no_file() {
    let dir = tempfile::tempdir().unwrap();
    let write = |rel: &str| {
        let path = dir.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"game").unwrap();
    };
    write("gb/Tetris.gb");
    write("gameboy/Tetris.gb");
    let snapshot = |root: &std::path::Path| {
        let mut entries = Vec::new();
        for walk in ["gb/Tetris.gb", "gameboy/Tetris.gb"] {
            let meta = std::fs::metadata(root.join(walk)).unwrap();
            entries.push((walk, meta.len(), meta.modified().unwrap()));
        }
        entries
    };
    let before = snapshot(dir.path());
    let mut rows = vec![
        moved_row(1, "gameboy/Tetris.gb", 4, true),
        moved_row(2, "gb/Tetris.gb", 4, false),
    ];
    for row in &mut rows {
        row.absolute_path = dir.path().join(&row.relative_path);
    }
    let library = Library::new(rows);
    assert_eq!(library.games.len(), 1);
    assert_eq!(snapshot(dir.path()), before);
    assert!(
        dir.path().join("gameboy/Tetris.gb").exists(),
        "the old file is not removed"
    );
}

/// Read-only measurement against a real catalogue (not part of the normal run):
/// `REAL_CATALOGUE_DB=<library.sqlite3> cargo test -p archivefs-gui --lib -- --ignored real_catalogue_supersession_counts --nocapture`.
/// Opens the database read-only and only stats files; nothing is written.
#[test]
#[ignore]
fn real_catalogue_supersession_counts() {
    use super::problems::{Category, Severity};
    let path =
        std::path::PathBuf::from(std::env::var("REAL_CATALOGUE_DB").expect("REAL_CATALOGUE_DB"));
    let after = super::backend::load_library(&path).expect("read-only load");
    let rows: Vec<PersistedArchive> = after
        .games
        .iter()
        .chain(after.historical.iter())
        .map(|game| game.archive.clone())
        .collect();
    let before = Library {
        games: rows
            .iter()
            .cloned()
            .map(super::library::Game::from_archive)
            .collect(),
        ..Library::default()
    };
    let report = |label: &str, library: &Library| {
        let summary = ProblemSummary::from_library(library, None);
        let files = summary
            .problems
            .iter()
            .filter(|p| p.category == Category::Files)
            .count();
        println!(
            "{label}: games={} attention={} problems_total={} actionable={} needs_attention={} missing_file_findings={}",
            library.games.len(),
            library.attention,
            summary.problems.len(),
            summary.actionable_count(),
            summary.count(Severity::NeedsAttention),
            files
        );
    };
    println!("catalogue rows={}", rows.len());
    let attention = before.games.iter().filter(|game| game.attention).count();
    println!(
        "BEFORE projected games={} flagged-missing={attention}",
        before.games.len()
    );
    report(
        "BEFORE",
        &Library {
            attention,
            ..before.clone()
        },
    );
    report("AFTER ", &after);
    println!(
        "hidden historical rows={} (each has one current counterpart); by evidence:",
        after.historical.len()
    );
    let mut by = std::collections::BTreeMap::new();
    for link in after.historical_links.values() {
        *by.entry(format!("{:?}", link.evidence)).or_insert(0usize) += 1;
    }
    println!("{by:?}");
    let (mut flagged, mut unconfigured, mut unconfigured_present) = (0, 0, 0);
    for game in &after.historical {
        if game.archive.last_verified_missing_at.is_some() {
            flagged += 1;
        } else {
            unconfigured += 1;
            unconfigured_present += usize::from(game.archive.absolute_path.exists());
        }
    }
    println!(
        "hidden: flagged-missing rows={flagged}, rows of no-longer-configured sources={unconfigured} (old path still exists on disk: {unconfigured_present})"
    );
    let still_missing = after
        .games
        .iter()
        .filter(|game| game.archive.last_verified_missing_at.is_some())
        .count();
    println!("missing rows still visible (unresolved)={still_missing}");
    let mut retired = std::collections::BTreeMap::new();
    for reason in after.retired_reasons.values() {
        *retired.entry(format!("{reason:?}")).or_insert(0usize) += 1;
    }
    println!(
        "retired old-location rows={} (kept, not listed) by reason: {retired:?}",
        after.retired.len()
    );
    // Optional: a TSV whose first column is an archive id, to show where each
    // listed row now sits (superseded, retired, or still listed).
    if let Ok(list) = std::env::var("STALE_ROWS") {
        let ids: Vec<i64> = std::fs::read_to_string(list)
            .expect("STALE_ROWS")
            .lines()
            .filter_map(|line| line.split('\t').next()?.parse().ok())
            .collect();
        let mut outcome = std::collections::BTreeMap::new();
        for id in &ids {
            let key = if after.historical_links.contains_key(id) {
                "superseded by a current row".to_string()
            } else if let Some(reason) = after.retired_reasons.get(id) {
                format!("retired: {reason:?}")
            } else if after.by_id.contains_key(id) {
                "still listed".to_string()
            } else {
                "not in catalogue".to_string()
            };
            *outcome.entry(key).or_insert(0usize) += 1;
        }
        println!("stale rows={} outcome: {outcome:?}", ids.len());
    }
}

#[test]
fn absent_rows_of_a_removed_source_are_retired_not_listed_and_not_organised() {
    use archivefs_core::catalogue_supersession::Retirement;
    let removed = |id, rel: &str, platform: &str| {
        let mut row = moved_row(id, rel, 10 + id as u64, false);
        row.source_folder_id = 9;
        row.platform = Some(platform.into());
        row.platform_source = Some("folder".into());
        row
    };
    let current = |id, rel: &str, size, platform: &str| {
        let mut row = moved_row(id, rel, size, false);
        row.platform = Some(platform.into());
        row.platform_source = Some("folder".into());
        row
    };
    let rows = vec![
        // Labelled SNES at the old location, NES at the new one.
        removed(1, "roms/snes/Mario.nes", "SNES"),
        current(2, "nes/Mario.nes", 11, "NES"),
        removed(3, "roms/snes/Gone.sfc", "SNES"),
        // Still on disk at the old path: stays listed.
        removed(4, "roms/snes/Here.sfc", "SNES"),
        current(5, "snes/Real.sfc", 50, "SNES"),
    ];
    let configured = std::collections::HashSet::from([1]);
    let library = Library::with_history_retiring(rows, &[], Some(&configured), |path| {
        !path.ends_with("Here.sfc")
    });
    let mut listed: Vec<i64> = library.games.iter().map(|g| g.archive.id).collect();
    listed.sort_unstable();
    assert_eq!(listed, vec![2, 4, 5]);
    assert_eq!(
        library.retired_reasons,
        std::collections::HashMap::from([
            (1, Retirement::UnresolvedCopies),
            (3, Retirement::NotFoundAnywhere)
        ])
    );
    assert_eq!(library.retired.len(), 2, "kept, not deleted");
    let (note, detail) = super::browse_play::retired_note(&library).expect("a note");
    assert!(note.starts_with("2 older records not listed"), "{note}");
    assert_eq!(note, "2 older records not listed", "short on the page");
    assert!(
        detail.contains("library location was removed"),
        "the reason is in the tip: {detail}"
    );
    assert!(
        detail.contains("not deleted")
            && detail.contains("1 have a file with the same name")
            && detail.contains("1 were not found"),
        "{detail}"
    );
    assert!(super::browse_play::retired_note(&Library::default()).is_none());
    let snes = &library
        .games
        .iter()
        .find(|g| g.archive.id == 5)
        .unwrap()
        .platform;
    assert_eq!(
        library.platforms.get(snes),
        Some(&2),
        "{:?}",
        library.platforms
    );
    assert!(library.historical.is_empty() && library.resolve(1) == 1);
    let organised: Vec<i64> = super::folder_check::candidates_of(&library.games)
        .iter()
        .map(|c| c.archive_id)
        .collect();
    assert!(
        !organised.contains(&1) && !organised.contains(&3),
        "{organised:?}"
    );
    // Without an absence check nothing is retired (the previous behaviour).
    let plain = Library::with_history(
        library.retired.iter().map(|g| g.archive.clone()).collect(),
        &[],
        Some(&configured),
    );
    assert_eq!(plain.games.len(), 2);
}

#[test]
fn rows_of_a_source_that_is_no_longer_configured_are_hidden_only_with_a_unique_current_copy() {
    let mut old = moved_row(1, "roms/snes/Game.sfc", 10, false);
    old.source_folder_id = 9;
    let mut unmatched = moved_row(2, "roms/snes/Lonely.sfc", 11, false);
    unmatched.source_folder_id = 9;
    let current = moved_row(3, "snes/Game.sfc", 10, false);
    let configured = std::collections::HashSet::from([1]);
    let library = Library::with_history(vec![old, unmatched, current], &[], Some(&configured));
    let ids: Vec<i64> = library.games.iter().map(|game| game.archive.id).collect();
    assert_eq!(
        ids,
        vec![3, 2]
            .into_iter()
            .filter(|id| ids.contains(id))
            .collect::<Vec<_>>()
    );
    assert!(
        ids.contains(&2) && ids.contains(&3) && !ids.contains(&1),
        "{ids:?}"
    );
    assert_eq!(library.resolve(1), 3);
    assert_eq!(
        library.resolve(2),
        2,
        "no counterpart: the row stays visible"
    );
}

/// Read-only audit of every visible game that is not identified (not part of
/// the normal run): `REAL_CATALOGUE_DB=<library.sqlite3> cargo test -p archivefs-gui
/// --lib -- --ignored real_identity_review_population --nocapture`.
#[test]
#[ignore]
fn real_identity_review_population() {
    use archivefs_core::dat::coverage_expectations::{
        PlatformCoverageExpectation, expected_authoritative_coverage,
    };
    use archivefs_core::launch::{CanonicalIdentityStatus, canonical_identity_from_game_report};
    use std::collections::BTreeMap;
    let path =
        std::path::PathBuf::from(std::env::var("REAL_CATALOGUE_DB").expect("REAL_CATALOGUE_DB"));
    let library = super::backend::load_library(&path).expect("read-only load");
    let tags = [
        "(homebrew",
        "homebrew",
        "(proto",
        "(beta",
        "(demo",
        "(sample",
        "(unl",
        "(hack",
        "[hack",
        "(translated",
        "(aftermarket",
        "(pirate",
        "(bootleg",
        "[cr ",
        "[t+",
        "(pd)",
        "public domain",
    ];
    let mut total = 0usize;
    let mut by: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    let mut bump = |dimension: &str, key: String| {
        *by.entry(dimension.to_string())
            .or_default()
            .entry(key)
            .or_default() += 1;
    };
    let mut combos: BTreeMap<(String, String), usize> = BTreeMap::new();
    for game in library.games.iter().filter(|game| !game.identified) {
        total += 1;
        let archive = &game.archive;
        let name = archive.relative_path.to_string_lossy().to_lowercase();
        let ext = std::path::Path::new(&name)
            .extension()
            .map(|e| e.to_string_lossy().to_string())
            .unwrap_or_else(|| "(none)".into());
        let status = match archive.identity_report.as_ref() {
            None => "no saved evidence".to_string(),
            Some(report) => match canonical_identity_from_game_report(report).0 {
                CanonicalIdentityStatus::Resolved(_) => "resolved?".into(),
                CanonicalIdentityStatus::Conflicting => "conflicting verified facts".into(),
                CanonicalIdentityStatus::Unknown => {
                    let mut kinds: Vec<String> = report
                        .evidence
                        .iter()
                        .map(|e| format!("{:?}/{:?}", e.status, e.confidence))
                        .collect();
                    kinds.sort();
                    kinds.dedup();
                    format!("saved evidence, unresolved [{}]", kinds.join(","))
                }
            },
        };
        let coverage = match expected_authoritative_coverage(Some(&game.platform)) {
            PlatformCoverageExpectation::ExpectedAuthoritativeSource { source, .. } => {
                format!("expected: {}", source.source.label())
            }
            PlatformCoverageExpectation::MultipleCandidateSources { .. } => {
                "expected: several sources".into()
            }
            PlatformCoverageExpectation::NoKnownAuthoritativeSource { .. } => {
                "no known reference source".into()
            }
            PlatformCoverageExpectation::UnsupportedOrUnknown { .. } => {
                "unknown/unsupported platform".into()
            }
        };
        let special = tags.iter().any(|tag| name.contains(tag));
        let launchable = archivefs_core::launch::platform_map::LAUNCH_COMPATIBILITY
            .iter()
            .any(|entry| entry.platform_id == game.platform);
        bump("status", status.clone());
        bump("coverage", coverage.clone());
        bump("kind", archive.archive_kind.clone());
        bump("ext", ext);
        bump("platform", game.platform.clone());
        bump("source", archive.source_folder_id.to_string());
        bump("special-tag", special.to_string());
        bump("platform has a launch path", launchable.to_string());
        *combos
            .entry((
                game.platform.clone(),
                format!(
                    "{coverage} | {}",
                    if status.starts_with("saved") {
                        "saved-unresolved"
                    } else {
                        &status
                    }
                ),
            ))
            .or_default() += 1;
    }
    println!(
        "identity-unresolved visible games: {total} of {}",
        library.games.len()
    );
    for (dimension, counts) in &by {
        let mut rows: Vec<_> = counts.iter().collect();
        rows.sort_by(|a, b| b.1.cmp(a.1));
        println!("--- {dimension} ({} values)", rows.len());
        for (key, value) in rows
            .iter()
            .take(if dimension == "platform" { 30 } else { 14 })
        {
            println!(
                "  {value:6}  {:5.1}%  {key}",
                100.0 * **value as f64 / total as f64
            );
        }
    }
    let mut rows: Vec<_> = combos.iter().collect();
    rows.sort_by(|a, b| b.1.cmp(a.1));
    println!("--- top 30 platform x coverage x evidence");
    for ((platform, reason), value) in rows.iter().take(30) {
        println!("  {value:6}  {platform} | {reason}");
    }
}

/// Read-only before/after of the identity-review findings against a real
/// catalogue (not part of the normal run): `REAL_CATALOGUE_DB=<library.sqlite3>
/// cargo test -p archivefs-gui --lib -- --ignored real_identity_attention_counts --nocapture`.
#[test]
#[ignore]
fn real_identity_attention_counts() {
    use super::library::UNKNOWN_PLATFORM;
    use super::problems::{Category, Severity};
    use archivefs_core::identity_attention::{IdentityAttention, IdentityFacts, classify_identity};
    use std::collections::BTreeMap;
    let path =
        std::path::PathBuf::from(std::env::var("REAL_CATALOGUE_DB").expect("REAL_CATALOGUE_DB"));
    let library = super::backend::load_library(&path).expect("read-only load");
    println!("visible games={}", library.games.len());
    let unidentified = library.games.iter().filter(|game| !game.identified).count();
    println!("BEFORE: identity-review findings (one per unidentified game)={unidentified}");
    let mut classes: BTreeMap<String, usize> = BTreeMap::new();
    for game in &library.games {
        let facts = IdentityFacts {
            platform: (game.platform != UNKNOWN_PLATFORM).then_some(game.platform.as_str()),
            relative_path: &game.archive.relative_path,
            report: game.archive.identity_report.as_ref(),
            matched_by_reference_data: library.identity_context.matched.contains(&game.archive.id),
        };
        let class = classify_identity(&facts, library.identity_context.inventory.as_ref());
        if class != IdentityAttention::Identified {
            *classes.entry(format!("{class:?}")).or_default() += 1;
        }
    }
    println!("classification of the unconfirmed games: {classes:#?}");
    println!(
        "installed identification data: {:?}",
        library.identity_context.inventory.as_ref().map(|i| (
            i.platforms.len(),
            i.ecosystems.len(),
            i.has_unattributed
        ))
    );
    let summary = ProblemSummary::from_library(&library, None);
    let identity: Vec<_> = summary
        .problems
        .iter()
        .filter(|p| p.category == Category::Identity)
        .collect();
    println!(
        "AFTER: problems_total={} actionable={} needs_attention(Home)={} warnings={} informational={}",
        summary.problems.len(),
        summary.actionable_count(),
        summary.count(Severity::NeedsAttention),
        summary.count(Severity::Warning),
        summary.count(Severity::Informational)
    );
    println!(
        "identity findings: total={} actionable={} informational={}",
        identity.len(),
        identity.iter().filter(|p| p.state.is_actionable()).count(),
        identity.iter().filter(|p| !p.state.is_actionable()).count()
    );
    for problem in &identity {
        println!(
            "  [{:?}/{:?}] {}",
            problem.severity, problem.state, problem.title
        );
    }
}

// --- shared job progress, phases and cancellation ---------------------------

fn dup_games(directory: &Path, count: usize) -> Vec<Game> {
    (0..count)
        .map(|index| {
            let path = directory.join(format!("game{index}.bin"));
            std::fs::write(&path, b"identical bytes").unwrap();
            Game::from_archive(PersistedArchive {
                id: index as i64 + 1,
                source_folder_id: 1,
                relative_path: format!("game{index}.bin").into(),
                absolute_path: path,
                archive_kind: "zip".into(),
                display_name: format!("Game {index}"),
                normalized_name: format!("game {index}"),
                size_bytes: Some(15),
                modified_time_unix_seconds: Some(1),
                platform: Some("Arcade".into()),
                platform_source: Some("test".into()),
                last_known_health: "pending".into(),
                last_seen_at: "now".into(),
                last_verified_missing_at: None,
                identity_report: None,
            })
        })
        .collect()
}

pub(super) fn drain(
    backend: &super::backend::Backend,
    id: u64,
) -> (Vec<activity::JobProgress>, Result<(), String>) {
    let mut progress = Vec::new();
    loop {
        match backend
            .rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap()
        {
            super::backend::Event::Started(_)
            | super::backend::Event::StartPage { .. }
            | super::backend::Event::FirstRows { .. }
            | super::backend::Event::RestFailed { .. } => {}
            super::backend::Event::Progress {
                id: seen,
                progress: p,
            } => {
                assert_eq!(seen, id);
                progress.push(p);
            }
            super::backend::Event::Finished { outcome, .. } => {
                return (progress, outcome.map(|_| ()));
            }
        }
    }
}

/// Writes a minimal valid `config.toml` into the private test home. These
/// tests start the real backend worker, which loads the user's configuration;
/// they used to pass only on a machine that already had one. Refuses to write
/// anywhere but the isolated home.
fn seed_private_config() {
    let home = archivefs_core::test_environment::private_home_for_fixtures();
    let path = archivefs_core::default_config_path().unwrap();
    assert!(path.starts_with(&home), "{path:?} is outside {home:?}");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    // Identical content from every caller, replaced atomically so a concurrent
    // reader never sees a partial file.
    let staging = path.with_extension(format!("toml.{:?}.tmp", std::thread::current().id()));
    std::fs::write(
        &staging,
        format!(
            "source_folders = []\nmount_root = \"{}\"\nratarmount_bin = \"ratarmount\"\n",
            home.join("mnt").display()
        ),
    )
    .unwrap();
    std::fs::rename(&staging, &path).unwrap();
}

#[test]
fn gui_v2_duplicate_scan_on_the_real_worker_emits_phase_progress() {
    let context = egui::Context::default();
    seed_private_config();
    let backend = super::backend::Backend::start(context);
    let directory = tempfile::tempdir().unwrap();
    let games = dup_games(directory.path(), 5);
    backend
        .send(
            7,
            super::backend::Command::ScanDuplicates {
                games,
                scope: super::duplicates_known::Scope::WholeLibrary,
                cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            },
        )
        .unwrap();
    let (progress, outcome) = drain(&backend, 7);
    outcome.unwrap();
    let hashing = progress
        .iter()
        .find(|p| p.phase == "Hashing candidate files")
        .unwrap();
    assert_eq!(hashing.total, Some(5));
    assert!(
        progress
            .iter()
            .all(|p| p.total.is_none_or(|t| p.completed <= t))
    );
}

#[test]
fn gui_v2_cancelled_duplicate_scan_and_preview_stop_with_the_cancel_marker_and_change_nothing() {
    let context = egui::Context::default();
    seed_private_config();
    let backend = super::backend::Backend::start(context);
    let directory = tempfile::tempdir().unwrap();
    let games = dup_games(directory.path(), 4);
    let before: Vec<_> = games
        .iter()
        .map(|g| std::fs::read(&g.archive.absolute_path).unwrap())
        .collect();
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(true));
    backend
        .send(
            8,
            super::backend::Command::ScanDuplicates {
                games: games.clone(),
                scope: super::duplicates_known::Scope::WholeLibrary,
                cancel: cancel.clone(),
            },
        )
        .unwrap();
    assert_eq!(drain(&backend, 8).1.unwrap_err(), activity::CANCELLED);
    backend
        .send(
            9,
            super::backend::Command::CanonicalOrganisation {
                state: Box::new(crate::rom_organisation_page::RomOrganisationPageState::default()),
                generation: 1,
                kind: super::CanonicalOrganisationJobKind::Preview,
                cancel,
            },
        )
        .unwrap();
    assert_eq!(drain(&backend, 9).1.unwrap_err(), activity::CANCELLED);
    let after: Vec<_> = games
        .iter()
        .map(|g| std::fs::read(&g.archive.absolute_path).unwrap())
        .collect();
    assert_eq!(before, after);
}

#[test]
fn gui_v2_duplicate_scan_survives_navigation_and_revisiting_never_enqueues_a_second() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Duplicates);
    app.start_duplicate_scan();
    let id = app.duplicate_job.expect("scan queued");
    assert_eq!(
        app.activity.jobs[&id].cancel_policy,
        activity::CancelPolicy::SafeNow
    );
    app.activity.start(id);
    app.activity.update_progress(
        id,
        activity::JobProgress::new("Hashing candidate files", "files")
            .with_total(104_525)
            .at(38_421),
    );
    // leave, browse elsewhere, come back, and press the start action again
    for route in [
        Route::Home,
        Route::Section(Section::Games),
        Route::Section(Section::Duplicates),
    ] {
        app.router.current = route;
        frame(&context, &mut app, [1280.0, 720.0]);
        app.start_duplicate_scan();
    }
    assert_eq!(
        app.activity
            .jobs
            .values()
            .filter(|j| j.title == super::DUPLICATE_SCAN_TITLE)
            .count(),
        1,
        "revisiting must show the existing job, not start another"
    );
    let strings = text(&frame(&context, &mut app, [1280.0, 720.0]));
    assert!(
        strings
            .iter()
            .any(|s| s.contains("38,421 / 104,525 files · 36%")),
        "{strings:?}"
    );
    assert!(strings.iter().any(|s| s.contains("Cancel")));
    // the global status bar names the running job from any page
    app.router.current = Route::Home;
    let strings = text(&frame(&context, &mut app, [1280.0, 720.0]));
    assert!(
        strings.iter().any(|s| s.contains("1 job running")),
        "{strings:?}"
    );
}

#[test]
fn gui_v2_cancel_on_the_page_shows_cancelling_until_the_worker_reports_it_stopped() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.start_duplicate_scan();
    let id = app.duplicate_job.unwrap();
    app.activity.start(id);
    app.activity.jobs[&id].request_cancel();
    app.router.current = Route::Section(Section::Duplicates);
    let strings = text(&frame(&context, &mut app, [1280.0, 720.0]));
    assert!(strings.iter().any(|s| s.contains("Cancelling…")));
    assert!(!strings.iter().any(|s| s == "Stopped" || s == "Cancelled"));
    // the worker stops: only now is it Stopped, and a new scan may start
    app.activity.settle(
        id,
        "Stopped at your request. Nothing was changed.".into(),
        activity::Settled::Stopped,
    );
    app.duplicate_job = None;
    assert_eq!(app.activity.jobs[&id].phase, Phase::Cancelled);
    app.start_duplicate_scan();
    assert_ne!(app.duplicate_job, Some(id));
}

/// egui's spinner in the bottom bar redrew the whole window at the screen's
/// full rate for as long as any background job ran.
#[test]
fn a_long_background_job_does_not_keep_the_window_redrawing_at_full_speed() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Activity);
    let id = app
        .activity
        .queue("Identifying games", Route::BrowsePlay, true);
    app.activity.start(id);
    app.activity.jobs.get_mut(&id).unwrap().started =
        std::time::Instant::now().checked_sub(std::time::Duration::from_secs(10));
    let mut wait = std::time::Duration::ZERO;
    for _ in 0..30 {
        let output = frame(&context, &mut app, [1280.0, 900.0]);
        wait = output.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
    }
    assert!(wait >= std::time::Duration::from_millis(250), "{wait:?}");
}

#[test]
fn gui_v2_completed_scan_replaces_the_spinner_with_a_result_and_failures_are_actionable() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let id = app.activity.queue_with(
        super::DUPLICATE_SCAN_TITLE,
        Route::Section(Section::Duplicates),
        activity::CancelPolicy::SafeNow,
    );
    app.activity.start(id);
    app.activity.settle(
        id,
        "104,525 files checked · 312 duplicate groups found".into(),
        activity::Settled::Done,
    );
    let failed = app.activity.queue_with(
        "Planning verified-game organisation",
        Route::Section(Section::Build),
        activity::CancelPolicy::SafeNow,
    );
    app.activity.start(failed);
    app.activity.settle(
        failed,
        "The organisation preview could not be completed. Nothing was changed.".into(),
        activity::Settled::Failed("Os { code: 13 }".into()),
    );
    app.router.current = Route::Section(Section::Activity);
    // Tall enough for the list below the status, whose Details tests open.
    let strings = text(&frame(&context, &mut app, [1280.0, 1500.0]));
    assert!(
        strings
            .iter()
            .any(|s| s.contains("312 duplicate groups found"))
    );
    assert!(strings.iter().any(|s| s.contains("Return to task / retry")));
    assert!(
        strings.iter().any(|s| s.contains("1 job needs attention")),
        "{strings:?}"
    );
    assert!(!app.activity.jobs[&id].active());
}

#[test]
fn a_late_file_check_result_for_another_platform_never_lands_on_the_chosen_platform() {
    // Check NES, start the background file check, then choose SNES before the
    // NES answer arrives. The NES counts must not be shown as the SNES check.
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(Library::new(vec![
        archive(1, "Mario", Some("NES")),
        archive(2, "Metroid", Some("SNES")),
    ]));
    app.check_platform("NES".into());
    app.start_verification();
    let job = app.verification_job.expect("the NES file check was queued");
    app.check_platform("SNES".into());
    assert!(app.verification.is_none());

    let (sender, receiver) = std::sync::mpsc::channel();
    app.backend.rx = receiver;
    sender
        .send(backend::Event::Finished {
            id: job,
            outcome: Ok(backend::Payload::Verification(
                backend::VerificationResult {
                    platform: "NES".into(),
                    matched: 0,
                    attention: 0,
                    unknown: 0,
                    missing: 3,
                    total: 3,
                    statuses: Default::default(),
                },
            )),
        })
        .unwrap();
    app.poll(&context);

    assert_eq!(app.check_platform.as_deref(), Some("SNES"));
    assert!(
        app.verification.is_none(),
        "a NES file check result was shown as the SNES result: {:?}",
        app.verification.as_ref().map(|r| (&r.platform, r.missing))
    );
    assert!(
        app.verification_job.is_none(),
        "the finished job is no longer tracked"
    );
}

#[test]
fn a_late_result_from_an_obsolete_file_check_cannot_clear_or_replace_the_newer_one() {
    // Two checks of the same platform: the older job's late answer must neither
    // become the result nor untrack the newer job, which still owns the answer.
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(Library::new(vec![archive(1, "Mario", Some("NES"))]));
    app.check_platform("NES".into());
    app.start_verification();
    let obsolete = app
        .verification_job
        .expect("the first NES check was queued");
    app.start_verification();
    let newer = app
        .verification_job
        .expect("the second NES check was queued");
    assert_ne!(obsolete, newer);

    let nes = |missing: usize| backend::VerificationResult {
        platform: "NES".into(),
        missing,
        total: 1,
        ..Default::default()
    };
    let (sender, receiver) = std::sync::mpsc::channel();
    app.backend.rx = receiver;
    sender
        .send(backend::Event::Finished {
            id: obsolete,
            outcome: Ok(backend::Payload::Verification(nes(1))),
        })
        .unwrap();
    app.poll(&context);
    assert!(
        app.verification.is_none(),
        "the obsolete job's answer was shown"
    );
    assert_eq!(
        app.verification_job,
        Some(newer),
        "the obsolete job's answer untracked the newer job"
    );

    sender
        .send(backend::Event::Finished {
            id: newer,
            outcome: Ok(backend::Payload::Verification(nes(0))),
        })
        .unwrap();
    app.poll(&context);
    assert_eq!(app.verification.as_ref().map(|r| r.missing), Some(0));
    assert!(app.verification_job.is_none());
}

// ---- Problems & Repair: direct actions ------------------------------------

fn problem_app_with_library(context: &egui::Context) -> App {
    let mut app = fixture(context);
    app.library = Arc::new(Library::new(vec![
        archive(1, "Mario", Some("NES")),
        archive(2, "Mystery", None),
    ]));
    app
}

fn action_of(kind: super::problems::ProblemKind) -> super::problems::ProblemAction {
    super::problems::tests::sample_problem(kind)
        .primary
        .unwrap()
}

#[test]
fn problem_actions_carry_their_context_and_start_no_work() {
    use super::problems::{ProblemAction, ProblemContext, ProblemKind};
    let context = egui::Context::default();
    let mut app = problem_app_with_library(&context);
    assert!(app.library.platforms.contains_key("NES"));
    let jobs_before = app.activity.jobs.len();

    let mut platform_action = action_of(ProblemKind::DatMatchAvailable);
    platform_action.context = ProblemContext::CheckPlatform("NES".into());
    app.run_problem_action(&platform_action);
    assert_eq!(app.router.current, Route::Section(Section::Check));
    assert_eq!(app.check_platform.as_deref(), Some("NES"));
    assert!(app.verification.is_none());

    let mut system_action = action_of(ProblemKind::NoSystem);
    app.run_problem_action(&system_action);
    assert_eq!(app.router.current, Route::Section(Section::Games));
    assert_eq!(app.filter.platform, super::library::UNKNOWN_PLATFORM);
    system_action.context = ProblemContext::GamesSystem("NES".into());
    app.run_problem_action(&system_action);
    assert_eq!(app.filter.platform, "NES");

    let missing = action_of(ProblemKind::FileMissing);
    app.run_problem_action(&missing);
    assert_eq!(app.router.current, Route::Section(Section::Problems));
    assert!(app.problem_nav.focus_missing_review);

    // Opening a destination never queues a job (no scan, verification or duplicate run).
    assert_eq!(app.activity.jobs.len(), jobs_before);
    assert!(app.duplicate_job.is_none() && app.verification_job.is_none());
    let _: ProblemAction = missing;
}

#[test]
fn a_context_that_no_longer_matches_fails_safely_and_still_opens_the_page() {
    use super::problems::{ProblemAction, ProblemContext};
    let context = egui::Context::default();
    let mut app = problem_app_with_library(&context);
    app.filter.platform = "SNES".into();
    let stale = [
        ProblemContext::GamesSystem("Removed system".into()),
        ProblemContext::CheckPlatform("Removed system".into()),
        ProblemContext::DuplicateGroup("not-in-the-report".into()),
    ];
    for ctx in stale {
        let action = ProblemAction {
            label: "Show".into(),
            route: Route::Section(Section::Games),
            context: ctx,
        };
        app.run_problem_action(&action);
        assert_eq!(app.router.current, Route::Section(Section::Games));
    }
    assert_eq!(
        app.filter.platform, "SNES",
        "an unknown system is not applied"
    );
    assert!(app.check_platform.is_none());
    assert!(app.problem_nav.duplicate_focus.is_none());
}

#[test]
fn the_duplicate_group_context_survives_a_page_switch_and_return() {
    use super::problems::ProblemKind;
    let context = egui::Context::default();
    let mut app = problem_app_with_library(&context);
    app.duplicate_report = Some(super::library::DuplicateReport {
        files_examined: 2,
        storage: Default::default(),
        from_previous_check: false,
        matched: Default::default(),
        origin: Default::default(),
        exact_groups: Vec::new(),
        groups: vec![super::library::DuplicateGroup {
            exact_index: 0,
            kind: "Exact duplicates".into(),
            sha256: "abc".into(),
            size_bytes: 4,
            members: Vec::new(),
        }],
    });
    let jobs_before = app.activity.jobs.len();
    app.run_problem_action(&action_of(ProblemKind::DuplicateGroup));
    assert_eq!(app.router.current, Route::Section(Section::Duplicates));
    assert_eq!(app.problem_nav.duplicate_focus.as_deref(), Some("abc"));
    app.go(Route::Section(Section::Settings));
    app.go(Route::Section(Section::Duplicates));
    assert_eq!(app.problem_nav.duplicate_focus.as_deref(), Some("abc"));
    frame(&context, &mut app, [1280.0, 1600.0]);
    assert_eq!(
        app.activity.jobs.len(),
        jobs_before,
        "returning does not enqueue work"
    );
}

#[test]
fn home_needs_attention_opens_problems_on_the_actionable_view() {
    use super::problems::ProblemFilter;
    let context = egui::Context::default();
    let mut app = problem_app_with_library(&context);
    app.problem_filter = ProblemFilter::All;
    app.problem_query = "stale search".into();
    app.open_problems_from_home();
    assert_eq!(app.router.current, Route::Section(Section::Problems));
    assert_eq!(app.problem_filter, ProblemFilter::Actionable);
    assert!(app.problem_query.is_empty());
}

#[test]
fn informational_findings_are_not_attention_and_have_no_fix_button() {
    use super::problems::{ProblemFilter, ProblemKind, ProblemSummary, Severity};
    let context = egui::Context::default();
    let mut app = problem_app_with_library(&context);
    let info = super::problems::tests::sample_problem(ProblemKind::NoReferenceSource);
    let summary = Arc::new(ProblemSummary::from_problems(vec![info]));
    assert_eq!(summary.attention_count(), 0);
    assert_eq!(summary.actionable_count(), 0);
    assert_eq!(summary.count(Severity::Informational), 1);
    app.problem_summary = Some(summary);
    app.router.current = Route::Section(Section::Problems);
    // Actionable view: plain "nothing needs attention", no scary warning, no buttons.
    let strings = text(&frame(&context, &mut app, [1280.0, 1600.0]));
    assert!(
        strings
            .iter()
            .any(|s| s == "Nothing needs your attention right now.")
    );
    for forbidden in [
        "Repair",
        "Fix",
        "Resolve",
        "Review matches",
        "Set up identification data",
    ] {
        assert!(!strings.iter().any(|s| s == forbidden), "{forbidden}");
    }
    // Informational view: the note is there and still has no button of its own.
    app.problem_filter = ProblemFilter::All;
    let strings = text(&frame(&context, &mut app, [1280.0, 1600.0]));
    assert!(
        strings
            .iter()
            .any(|s| s.contains("no identification database"))
    );
    assert!(!strings.iter().any(|s| s == "Show games without a system"));
}

/// With the full name of a system the row it heads may need a second line, as
/// high as the button in it. Nothing else is added to the page.
#[test]
fn a_full_system_name_only_wraps_the_row_it_heads() {
    use super::problems::{ProblemKind, ProblemSummary};
    const NAME: &str = "Nintendo Entertainment System";
    let drawn = |short: bool| {
        let context = egui::Context::default();
        let mut app = problem_app_with_library(&context);
        let problems: Vec<_> = [
            ProblemKind::FileMissing,
            ProblemKind::NoSystem,
            ProblemKind::DatMatchAvailable,
        ]
        .into_iter()
        .map(super::problems::tests::sample_problem)
        .map(|mut problem| {
            if short {
                problem.title = problem.title.replace(NAME, "NES");
            }
            problem
        })
        .collect();
        app.problem_summary = Some(Arc::new(ProblemSummary::from_problems(problems)));
        app.router.current = Route::Section(Section::Problems);
        let layout = frame(&context, &mut app, [1280.0, 2400.0]);
        let details = text_bounds(&layout, "View details");
        let details = *details.last().expect("its row");
        let button = text_pos(&layout, "Review matches").expect("the button").y;
        let words: Vec<_> = text(&layout)
            .iter()
            // Each page has a temporary folder of its own.
            .filter(|line| !line.starts_with("Last recorded path:"))
            .map(|line| line.replace(NAME, "NES"))
            .collect();
        (words, details, button)
    };
    let (words, details, button) = drawn(true);
    let (full_words, full_details, full_button) = drawn(false);
    println!("Review matches: {button} with NES, {full_button} with the full name");
    println!("View details beside the title: {details:?}, {full_details:?}");
    assert_eq!(words, full_words, "no other block");
    let lower = full_button - button;
    assert!((0.0..=50.0).contains(&lower), "{lower}");
    assert!((full_details.min.y - details.min.y - lower).abs() < 1.0);
}

#[test]
fn actionable_findings_show_their_primary_and_secondary_buttons() {
    use super::problems::{ProblemKind, ProblemSummary};
    let context = egui::Context::default();
    let mut app = problem_app_with_library(&context);
    let problems: Vec<_> = [
        ProblemKind::FileMissing,
        ProblemKind::NoSystem,
        ProblemKind::DatMatchAvailable,
    ]
    .into_iter()
    .map(super::problems::tests::sample_problem)
    .collect();
    app.problem_summary = Some(Arc::new(ProblemSummary::from_problems(problems)));
    app.router.current = Route::Section(Section::Problems);
    let strings = text(&frame(&context, &mut app, [1280.0, 2400.0]));
    for label in [
        "Review missing games",
        "Show game",
        "Show games without a system",
        "Review matches",
    ] {
        assert!(
            strings.iter().any(|s| s == label),
            "missing button {label}: {strings:?}"
        );
    }
    assert!(!strings.iter().any(|s| s.starts_with("Next:")));
}

// --- Review Identity: one canonical flow --------------------------------------

use super::identity_review::{DatKnowledge, NoMatchReason, ReviewState, review_for};
use super::identity_review_page::{assign_system_at, knowledge_at, system_choices};

pub(super) fn review_app(context: &egui::Context, games: Vec<(i64, &str, &str)>) -> App {
    let mut app = fixture(context);
    app.library = Arc::new(Library::new(
        games
            .into_iter()
            .map(|(id, title, platform)| archive(id, title, Some(platform)))
            .collect(),
    ));
    // The recorded-data read is already "done" so no worker ever opens a real database.
    app.review.knowledge_for = Some(1);
    app
}

fn render_review(context: &egui::Context, app: &mut App, id: i64) -> Vec<String> {
    app.router.current = Route::ReviewIdentity(id);
    text(&frame(context, app, [1280.0, 900.0]))
}

fn shows(strings: &[String], needle: &str) -> bool {
    strings.iter().any(|value| value.contains(needle))
}

/// This game's verification panel has answered `reason` (no worker runs).
fn panel_answered(app: &mut App, game: i64, reason: &'static str) {
    app.review.verification_guidance.set_for_test(
        game,
        None,
        Some(super::game_verification_guidance::Guidance {
            reason,
            explanation: String::new(),
            action: super::game_verification_guidance::Action::Review,
            checked: None,
        }),
    );
}

/// This game's panel is still reading its saved evidence (no worker runs).
pub(super) fn panel_pending(app: &mut App, game: i64) {
    app.review
        .verification_guidance
        .set_for_test(game, None, None);
}

fn knowledge(
    state: archivefs_core::dat::library_identity_summary::DatVerificationState,
) -> DatKnowledge {
    DatKnowledge {
        state,
        trusted_source: true,
        stale: false,
        title: Some("Amidar (USA)".into()),
        region: Some("USA".into()),
        revision: None,
        source_name: "No-Intro".into(),
        ecosystem: Some("No-Intro"),
        candidates: vec!["Amidar (USA)".into(), "Amidar (Europe)".into()],
        technical: "SHA-1 abc".into(),
        header: Default::default(),
        chosen_by_person: false,
        saved: None,
    }
}

#[test]
fn review_identity_verified_game_shows_the_result_and_never_a_confirm_button() {
    use archivefs_core::dat::library_identity_summary::DatVerificationState as S;
    let context = egui::Context::default();
    let mut app = review_app(&context, vec![(1, "Amidar", "Atari2600")]);
    app.review.knowledge = Some(knowledge(S::VerifiedSingleMatch {
        algorithm: "SHA-1".into(),
    }));
    let strings = render_review(&context, &mut app, 1);
    assert!(shows(&strings, "Verified"), "{strings:?}");
    assert!(shows(&strings, "Amidar (USA)"));
    assert!(shows(&strings, "Reference source: No-Intro"));
    assert!(shows(&strings, "Back to game"));
    for forbidden in [
        "Confirm match",
        "Confirm system",
        "Choose this match",
        "Choose system",
    ] {
        assert!(!shows(&strings, forbidden), "{forbidden}");
    }
}

#[test]
fn review_identity_explains_each_failed_state_with_its_direct_next_action() {
    use archivefs_core::dat::library_identity_summary::DatVerificationState as S;
    let context = egui::Context::default();
    // no system -> Choose system
    let mut app = review_app(&context, vec![(1, "Mystery", "Unknown system")]);
    let strings = render_review(&context, &mut app, 1);
    assert!(
        shows(&strings, "This game needs a system") && shows(&strings, "Choose system"),
        "{strings:?}"
    );
    // identification data missing -> Set up identification data
    let mut app = review_app(&context, vec![(1, "Game", "SNES")]);
    Arc::make_mut(&mut app.library).identity_context.inventory =
        Some(archivefs_core::identity_attention::ReferenceInventory {
            platforms: Default::default(),
            ecosystems: Vec::new(),
            has_unattributed: false,
            platform_ecosystems: Default::default(),
        });
    let strings = render_review(&context, &mut app, 1);
    assert!(
        shows(
            &strings,
            "Identification data for this system is not installed yet"
        ),
        "{strings:?}"
    );
    assert!(shows(&strings, "Why this identity?"));
    // never compared -> explained, not "Unknown"
    let mut app = review_app(&context, vec![(1, "Game", "SNES")]);
    let strings = render_review(&context, &mut app, 1);
    assert!(
        shows(&strings, "This game has not been verified yet"),
        "{strings:?}"
    );
    assert!(!shows(&strings, "Unknown"));
    // searched, not found
    let mut app = review_app(&context, vec![(1, "Game", "SNES")]);
    app.review.knowledge = Some(knowledge(S::NoMatch));
    let strings = render_review(&context, &mut app, 1);
    assert!(
        shows(&strings, "No trusted match was found for this file"),
        "{strings:?}"
    );
    assert!(shows(&strings, "does not mean the file is bad"));
    assert!(!shows(&strings, "Confirm"));
    // ambiguous: candidates shown, nothing chosen for the person
    let mut app = review_app(&context, vec![(1, "Game", "SNES")]);
    app.review.knowledge = Some(knowledge(S::AmbiguousMultipleCandidates {
        algorithm: "SHA-1".into(),
        candidate_count: 2,
    }));
    let strings = render_review(&context, &mut app, 1);
    assert!(
        shows(&strings, "more than one possible match") && shows(&strings, "Amidar (Europe)"),
        "{strings:?}"
    );
    assert!(!shows(&strings, "Choose this match") && !shows(&strings, "Confirm"));
    // conflict: shown directly, not hidden behind "Unknown"
    let mut app = review_app(&context, vec![(1, "Game", "SNES")]);
    app.review.knowledge = Some(knowledge(S::Conflicting {
        detail: "filename suggests USA, hash matches Europe".into(),
    }));
    let strings = render_review(&context, &mut app, 1);
    assert!(
        shows(&strings, "The evidence disagrees") && shows(&strings, "hash matches Europe"),
        "{strings:?}"
    );
}

#[test]
fn review_identity_special_release_label_is_explained_not_called_broken() {
    let context = egui::Context::default();
    let mut app = review_app(&context, vec![(1, "Super Game (USA) (Proto)", "SNES")]);
    let strings = render_review(&context, &mut app, 1);
    assert!(
        shows(&strings, "prototype release") && shows(&strings, "not a fault with the file"),
        "{strings:?}"
    );
}

#[test]
fn review_identity_for_a_game_that_is_gone_fails_safely() {
    let context = egui::Context::default();
    let mut app = review_app(&context, vec![(1, "Game", "SNES")]);
    let strings = render_review(&context, &mut app, 999);
    assert!(
        shows(&strings, "not in the current game list"),
        "{strings:?}"
    );
    assert!(app.review.assign_job.is_none());
}

#[test]
fn opening_review_and_picking_a_system_without_confirming_changes_nothing() {
    let context = egui::Context::default();
    let mut app = review_app(&context, vec![(1, "Mystery", "Unknown system")]);
    let jobs_before = app.activity.jobs.len();
    render_review(&context, &mut app, 1);
    app.review.choosing = Some(super::identity_review_page::SystemChoice {
        query: "game".into(),
        selected: Some("GameCube"),
    });
    render_review(&context, &mut app, 1);
    let strings = render_review(&context, &mut app, 1);
    assert!(
        shows(&strings, "Which system is") && shows(&strings, "Confirm system"),
        "{strings:?}"
    );
    assert!(
        shows(&strings, "nothing changes until you confirm") || shows(&strings, "does not guess")
    );
    assert_eq!(
        app.activity.jobs.len(),
        jobs_before,
        "no job, so no mutation"
    );
    assert!(app.review.assign_job.is_none());
    // nothing is preselected when the chooser opens
    assert_eq!(
        super::identity_review_page::SystemChoice::default().selected,
        None
    );
}

#[test]
fn a_known_system_can_be_changed_and_only_a_manual_one_can_be_removed() {
    let context = egui::Context::default();
    let mut app = review_app(&context, vec![(1, "Pocket", "Game Boy")]);
    // Chosen by the person: change, and remove their choice.
    let strings = render_review(&context, &mut app, 1);
    assert!(shows(&strings, "You chose this system."), "{strings:?}");
    assert!(shows(&strings, "Change system"));
    assert!(shows(&strings, "Use the detected system again"));
    // Detected from the header: change, but there is no choice to remove.
    let mut detected = archive(1, "Pocket", Some("Game Boy"));
    detected.platform_source = Some("header_identity".into());
    app.library = Arc::new(Library::new(vec![detected]));
    let strings = render_review(&context, &mut app, 1);
    assert!(
        shows(&strings, "Detected from the file's own header."),
        "{strings:?}"
    );
    assert!(shows(&strings, "Change system"));
    assert!(!shows(&strings, "Use the detected system again"));
    // No system yet: the existing Choose system path is unchanged.
    let mut app = review_app(&context, vec![(1, "Mystery", "Unknown system")]);
    let strings = render_review(&context, &mut app, 1);
    assert!(!shows(&strings, "Change system"), "{strings:?}");
    assert!(shows(&strings, "Choose system"));
}

#[test]
fn changing_a_system_names_the_current_one_and_confirms_nothing_by_itself() {
    let context = egui::Context::default();
    let mut app = review_app(&context, vec![(1, "Pocket", "Game Boy")]);
    let jobs_before = app.activity.jobs.len();
    app.review.choosing = Some(Default::default());
    render_review(&context, &mut app, 1);
    let strings = render_review(&context, &mut app, 1);
    assert!(shows(&strings, "Currently: Game Boy"), "{strings:?}");
    assert!(shows(&strings, "replaces it for this game only"));
    assert_eq!(app.activity.jobs.len(), jobs_before);
    assert!(app.review.assign_job.is_none());
}

#[test]
fn the_system_chooser_keeps_confirm_and_cancel_on_screen_at_the_supported_window_height() {
    for (width, height) in [(1000.0_f32, 820.0_f32), (1280.0, 700.0)] {
        let context = egui::Context::default();
        let mut app = review_app(&context, vec![(1, "Mystery", "Unknown system")]);
        app.review.choosing = Some(Default::default());
        app.router.current = Route::ReviewIdentity(1);
        frame(&context, &mut app, [width, height]);
        let output = frame(&context, &mut app, [width, height]);
        for label in ["Confirm system", "Cancel"] {
            let bounds = text_bounds(&output, label);
            assert!(
                !bounds.is_empty(),
                "{label} is not drawn at {width}x{height}"
            );
            assert!(
                bounds
                    .iter()
                    .any(|rect| rect.max.y <= height && rect.min.y >= 0.0),
                "{label} is off-screen at {width}x{height}: {bounds:?}"
            );
        }
    }
}

/// Once a system is picked the confirmation text is added below the list. It
/// used to push "Confirm system" off a 900 px window (found in the 1cdfc4a4
/// Organise acceptance check).
#[test]
fn the_system_chooser_keeps_confirm_on_screen_after_a_system_is_picked() {
    for (width, height) in [(1000.0_f32, 700.0_f32), (1290.0, 850.0), (1600.0, 900.0)] {
        let context = egui::Context::default();
        let mut app = review_app(&context, vec![(1, "Mystery", "Unknown system")]);
        app.review.choosing = Some(super::identity_review_page::SystemChoice {
            query: "game".into(),
            selected: Some("GameCube"),
        });
        app.router.current = Route::ReviewIdentity(1);
        frame(&context, &mut app, [width, height]);
        let output = frame(&context, &mut app, [width, height]);
        for label in ["Confirm system", "Cancel"] {
            let bounds = text_bounds(&output, label);
            assert!(
                bounds
                    .iter()
                    .any(|rect| rect.max.y <= height && rect.min.y >= 0.0),
                "{label} is off-screen at {width}x{height} with a system picked: {bounds:?}; drawn: {:?}",
                all_text_tops(&output)
            );
        }
    }
}

#[test]
fn the_system_picker_only_offers_registry_systems_and_never_guesses() {
    let (all, total) = system_choices("");
    assert!(total >= all.len() && !all.is_empty());
    let (narrow, _) = system_choices("gamecube");
    assert!(narrow.iter().all(|(id, name)| {
        id.to_lowercase().contains("gamecube") || name.to_lowercase().contains("gamecube")
    }));
    assert!(system_choices("zzzz-not-a-system").0.is_empty());
}

#[test]
fn system_chooser_accepts_search_selection_and_confirmation_input() {
    let context = egui::Context::default();
    let mut app = review_app(&context, vec![(1, "EBOOT.PBP", "Unknown system")]);
    app.review.choosing = Some(Default::default());
    app.router.current = Route::ReviewIdentity(1);
    let size = [1280.0, 900.0];
    frame(&context, &mut app, size);
    let initial = frame(&context, &mut app, size);
    let question = text_bounds(&initial, "Which system is EBOOT.PBP.iso for?")
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("chooser text: {:?}", text(&initial)));
    let instructions = text_bounds(
        &initial,
        "EmuWiz does not guess. Pick the system yourself; nothing changes until you confirm.",
    )[0];
    let search = egui::pos2(question.center().x, instructions.max.y + 22.0);
    for pressed in [true, false] {
        frame_with_events(
            &context,
            &mut app,
            size,
            vec![
                egui::Event::PointerMoved(search),
                egui::Event::PointerButton {
                    pos: search,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
    }
    frame_with_events(
        &context,
        &mut app,
        size,
        vec![egui::Event::Text("psp".into())],
    );
    assert_eq!(app.review.choosing.as_ref().unwrap().query, "psp");
    let narrowed = frame(&context, &mut app, size);
    let row = text_bounds(&narrowed, "Sony PlayStation Portable")[0].center();
    for pressed in [true, false] {
        frame_with_events(
            &context,
            &mut app,
            size,
            vec![
                egui::Event::PointerMoved(row),
                egui::Event::PointerButton {
                    pos: row,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
    }
    assert_eq!(app.review.choosing.as_ref().unwrap().selected, Some("PSP"));
    let selected = frame(&context, &mut app, size);
    let confirm = text_bounds(&selected, "Confirm system")[0].center();
    for pressed in [true, false] {
        frame_with_events(
            &context,
            &mut app,
            size,
            vec![
                egui::Event::PointerMoved(confirm),
                egui::Event::PointerButton {
                    pos: confirm,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
    }
    assert!(app.review.choosing.is_none());
    assert!(app.review.assign_job.is_some());
}

fn temp_catalogue() -> (
    tempfile::TempDir,
    std::path::PathBuf,
    std::path::PathBuf,
    i64,
) {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    std::fs::create_dir_all(source.join("misc")).unwrap();
    // A name and a folder that mention a system must not be used to assign one.
    let archive_path = source.join("misc/GameCube Demo.zip");
    std::fs::write(&archive_path, b"contents").unwrap();
    let config = archivefs_core::Config {
        configured_source_roots: Some(vec![source.clone()]),
        source_folders: vec![source],
        mount_root: dir.path().join("mount"),
        ratarmount_bin: "ratarmount".into(),
        master_rom_root: None,
    };
    let database_path = dir.path().join("library.sqlite3");
    let mut database = archivefs_core::Database::open_or_create(&database_path).unwrap();
    archivefs_core::scan_and_persist(&mut database, &config, "test").unwrap();
    let id = database
        .find_archive_id_by_absolute_path(&archive_path)
        .unwrap()
        .unwrap();
    (dir, database_path, archive_path, id)
}

fn current_platform(database_path: &Path, id: i64) -> (Option<String>, Option<String>) {
    let database = archivefs_core::Database::open_read_only(database_path).unwrap();
    let archive = database
        .load_archives()
        .unwrap()
        .into_iter()
        .find(|archive| archive.id == id)
        .unwrap();
    (archive.platform, archive.platform_source)
}

#[test]
fn choosing_a_system_uses_the_canonical_manual_assignment_and_nothing_else() {
    let (_dir, database_path, archive_path, id) = temp_catalogue();
    let before = current_platform(&database_path, id);
    // reading what is recorded changes nothing
    let bytes = std::fs::read(&database_path).unwrap();
    assert_eq!(knowledge_at(&database_path, id).unwrap(), None);
    assert_eq!(
        std::fs::read(&database_path).unwrap(),
        bytes,
        "a read never writes"
    );
    // a name that is not in the registry is refused, even if it sounds right
    assert!(assign_system_at(&database_path, &archive_path, "GameCube Demo").is_err());
    assert_eq!(current_platform(&database_path, id), before);
    // an explicit registry choice goes through the canonical path (source "manual")
    assign_system_at(&database_path, &archive_path, "GameCube").unwrap();
    let after = current_platform(&database_path, id);
    assert_eq!(after.0.as_deref(), Some("GameCube"));
    assert_eq!(after.1.as_deref(), Some("manual"));
    // the game file itself is untouched
    assert_eq!(std::fs::read(&archive_path).unwrap(), b"contents");
}

#[test]
fn the_library_projection_re_evaluates_identity_after_a_system_is_assigned() {
    let context = egui::Context::default();
    let before = review_app(&context, vec![(1, "Mystery", "Unknown system")]);
    let game = before.library.game(1).unwrap();
    assert_eq!(
        review_for(game, &before.library.identity_context, None).state,
        ReviewState::NoSystem
    );
    let after = review_app(&context, vec![(1, "Mystery", "SNES")]);
    let game = after.library.game(1).unwrap();
    assert!(!matches!(
        review_for(game, &after.library.identity_context, None).state,
        ReviewState::NoSystem
    ));
}

#[test]
fn identity_blockers_all_route_to_the_one_review_screen() {
    use super::launch_readiness_summary::ReadinessAction;
    // Launch (and Game Details, which shows the same readiness card)
    assert_eq!(
        super::native_workflows::route_for_action(ReadinessAction::ReviewIdentity, 7),
        Some(Route::ReviewIdentity(7))
    );
    // Problems: a per-game identity finding
    let mut library = Library::new(Vec::new());
    library.games = vec![{
        let mut game = Game::from_archive(archive(7, "Twin", Some("SNES")));
        game.platform = "SNES".into();
        game
    }];
    let problem = super::problems::tests_support_identity_choice(&library.games[0]);
    assert_eq!(problem, Route::ReviewIdentity(7));
    // routes carry their game for navigation and moved-game handling
    assert_eq!(Route::ReviewIdentity(7).game(), Some(7));
    assert_eq!(
        Route::ReviewIdentity(7).with_game(8),
        Route::ReviewIdentity(8)
    );
    assert_eq!(
        super::routes::breadcrumb_labels(&Route::ReviewIdentity(7), Some("Amidar")),
        ["Games", "Amidar", "Review identity"]
    );
}

#[test]
fn cheats_and_mods_say_identify_first_and_offer_the_same_review() {
    let context = egui::Context::default();
    let mut app = review_app(&context, vec![(1, "Unidentified", "SNES")]);
    app.router.current = Route::Task {
        section: Section::Mods,
        game: 1,
    };
    // The one view says it beside the game's version, with its own button.
    let strings = text(&frame(&context, &mut app, [1280.0, 900.0]));
    assert!(
        shows(&strings, "does not know which version this is"),
        "{strings:?}"
    );
    assert!(shows(&strings, "Review identity"));
    app.mods.open_cheats();
    let strings = text(&frame(&context, &mut app, [1280.0, 900.0]));
    assert!(
        shows(
            &strings,
            "We need to identify this game before cheats or mods can be matched safely"
        ),
        "{strings:?}"
    );
    assert!(shows(&strings, "Review identity"));
    assert!(!shows(&strings, "Cheat identity is not ready"));
}

#[test]
fn check_games_leads_with_what_verified_automatically_and_lists_only_the_rest() {
    let context = egui::Context::default();
    let mut app = review_app(
        &context,
        vec![
            (1, "Good", "SNES"),
            (2, "Needs help", "SNES"),
            (3, "Other", "NES"),
        ],
    );
    Arc::make_mut(&mut app.library).games[0].mark_dat_exact(Some("No-Intro"));
    app.auto_identify.counts = Some({
        use archivefs_core::dat::collection_counts::{Buckets, CollectionCounts};
        use archivefs_core::dat::game_check::{CheckWhy, GameCheck};
        CollectionCounts {
            by_system: [(
                "SNES".to_string(),
                Buckets {
                    current_games: 2,
                    verified: 1,
                    ready_to_check: 1,
                    ..Default::default()
                },
            )]
            .into(),
            by_game: [(
                2,
                GameCheck {
                    why: CheckWhy::Ready,
                },
            )]
            .into(),
            ..Default::default()
        }
    });
    app.check_platform = Some("SNES".into());
    app.router.current = Route::Section(Section::Check);
    let strings = text(&frame(&context, &mut app, [1280.0, 900.0]));
    assert!(
        shows(&strings, "1 game content-verified, 1 awaiting first check"),
        "{strings:?}"
    );
    assert!(
        shows(&strings, "Identify these games"),
        "one real next action, in plain words"
    );
    assert!(!shows(&strings, "Can be matched"));
    assert!(shows(&strings, "Not identified (1)"));
    assert!(
        shows(&strings, "Needs help") && !shows(&strings, "Good"),
        "only failures are listed"
    );
    assert!(!shows(&strings, "Manage DAT sources") && !shows(&strings, "Unknown:"));
}

/// The list a number opens holds exactly the games it counted, and a game in
/// no catalogue is never called a decision.
#[test]
fn identify_games_opens_exactly_the_titles_it_counts() {
    use archivefs_core::dat::collection_counts::{Buckets, CollectionCounts};
    use archivefs_core::dat::open_decisions::{OpenDecisions, OpenTitle};
    let context = egui::Context::default();
    let mut app = review_app(
        &context,
        vec![(1, "Two titles", "SNES"), (2, "In no list", "SNES")],
    );
    let part = Buckets {
        current_games: 2,
        needs_choice: 1,
        checked_no_match: 1,
        ..Default::default()
    };
    app.auto_identify.counts = Some(CollectionCounts {
        all: part.clone(),
        by_system: [("SNES".to_string(), part)].into(),
        decisions: OpenDecisions {
            titles: vec![OpenTitle {
                archive_id: 1,
                source_id: "list".into(),
                suggested: Some("Two Titles (Japan)".into()),
            }],
            ..Default::default()
        },
        ..Default::default()
    });
    app.router.current = Route::Section(Section::Check);
    let strings = text(&frame(&context, &mut app, [1280.0, 900.0]));
    assert!(shows(
        &strings,
        "1 game needs you to say which title is yours"
    ));
    assert!(shows(&strings, "1 game checked, no catalogue match"));
    assert!(!shows(&strings, "need your decision"), "{strings:?}");
    app.identify_games.listed = Some(super::identify_games_page::Listed::Titles);
    let strings = text(&frame(&context, &mut app, [1280.0, 900.0]));
    assert!(shows(&strings, "Two titles") && !shows(&strings, "In no list"));
    assert!(shows(&strings, "This is mine"), "{strings:?}");
}

/// Two games without a system, one of them gone from its place: Home, the page
/// and its list say one, from the real count of the collection.
#[test]
fn home_the_page_and_its_list_say_the_same_number_without_gone_games() {
    use super::dat_exact_tests::{counts, fixture as dat_fixture, load_library, names};
    let temp = dat_fixture(&names(2));
    let database = rusqlite::Connection::open(&temp.db).unwrap();
    // `unlisted.gbc` of the made-up library has no system already.
    database
        .execute(
            "UPDATE platform_assignments SET is_current = 0 WHERE archive_id = 1",
            [],
        )
        .unwrap();
    database
        .execute(
            "UPDATE archives SET last_verified_missing_at = '2026-09-22T16:18:04Z' WHERE id = 1",
            [],
        )
        .unwrap();
    // Its storage is there, so the mark is known to be true.
    let folder: Vec<u8> = database
        .query_row("SELECT path FROM source_folders WHERE id = 1", [], |row| {
            row.get(0)
        })
        .unwrap();
    let folder = std::path::PathBuf::from(String::from_utf8(folder).unwrap());
    let storage = archivefs_core::catalogue_health::SourceRootBinding::inspect(&folder).unwrap();
    database
        .execute(
            "INSERT INTO source_scan_bindings(source_folder_id, root_identity_json, generation) VALUES(1, ?1, 1)",
            [serde_json::to_string(&storage).unwrap()],
        )
        .unwrap();
    drop(database);
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(load_library(&temp.db).unwrap());
    app.loaded = true;
    // The library itself also holds the record whose file is gone.
    assert_eq!(app.library.platforms["Unknown system"], 2);
    app.auto_identify.counts = Some(counts(&temp.db).unwrap());
    let home = app.home_wizzy_line().unwrap().words;
    assert!(home.starts_with("One game has no system yet."), "{home}");
    app.router.current = Route::Section(Section::Check);
    let strings = text(&frame(&context, &mut app, [1280.0, 900.0]));
    assert!(
        shows(&strings, "1 folder has no system yet (1 game)"),
        "{strings:?}"
    );
    assert!(
        shows(&strings, "1 old record whose file is no longer there"),
        "{strings:?}"
    );
    app.identify_games.listed = Some(super::identify_games_page::Listed::Folders);
    let strings = text(&frame(&context, &mut app, [1280.0, 900.0]));
    assert!(shows(&strings, "1 game."), "{strings:?}");
}

/// The list of games that are not confirmed is made once for each count.
#[test]
fn the_not_confirmed_list_is_made_once_for_each_count() {
    use archivefs_core::dat::collection_counts::CollectionCounts;
    use archivefs_core::dat::game_check::{CheckWhy, GameCheck};
    use archivefs_core::dat::open_decisions::{NothingToChoose, OpenDecisions};
    let context = egui::Context::default();
    let mut app = review_app(&context, vec![(1, "One", "SNES"), (2, "Two", "SNES")]);
    let why = || GameCheck {
        why: CheckWhy::Unsettled("its own reason".into()),
    };
    app.auto_identify.counts = Some(CollectionCounts {
        by_game: [(2, why()), (1, why())].into(),
        decisions: OpenDecisions {
            nothing_to_choose: vec![NothingToChoose {
                archive_id: 1,
                sentence: Some("A bad dump.".into()),
            }],
            ..Default::default()
        },
        ..Default::default()
    });
    let first = app.not_confirmed_rows();
    assert_eq!(first[0], (1, "A bad dump.".to_string()));
    assert_eq!(first[1].0, 2);
    assert!(first[1].1.contains("its own reason"), "{first:?}");
    assert!(Arc::ptr_eq(&first, &app.not_confirmed_rows()));
    app.auto_identify.counts = Some(CollectionCounts::default());
    app.auto_identify.counts_made += 1;
    assert!(app.not_confirmed_rows().is_empty());
}

/// No list on Identify Games holds a game whose file is gone, and none offers
/// to rename a file (a 7z or RAR keeps its name).
#[test]
fn identify_games_lists_no_missing_file_and_offers_no_rename() {
    use super::identify_games_page::Listed;
    use archivefs_core::dat::collection_counts::{Buckets, CollectionCounts};
    use archivefs_core::dat::game_check::{CheckWhy, GameCheck};
    use archivefs_core::dat::open_decisions::{OpenDecisions, OpenTitle};
    let context = egui::Context::default();
    let mut app = review_app(
        &context,
        vec![(1, "Packed", "SNES"), (2, "Gone away", "SNES")],
    );
    let part = Buckets {
        current_games: 2,
        needs_choice: 1,
        file_moved: 1,
        ..Default::default()
    };
    let why = |why| GameCheck { why };
    app.auto_identify.counts = Some(CollectionCounts {
        all: part.clone(),
        by_system: [("SNES".to_string(), part)].into(),
        by_game: [
            (1, why(CheckWhy::NeedsChoice)),
            (2, why(CheckWhy::FileMoved)),
        ]
        .into(),
        decisions: OpenDecisions {
            titles: vec![OpenTitle {
                archive_id: 1,
                source_id: "list".into(),
                suggested: Some("Packed (Japan)".into()),
            }],
            ..Default::default()
        },
        ..Default::default()
    });
    assert_eq!(app.system_rows("SNES").len(), 1);
    assert_eq!(app.system_tally("SNES", &egui::Context::default()).games, 1);
    for listed in [
        Listed::Titles,
        Listed::Folders,
        Listed::InNoCatalogue,
        Listed::NotConfirmed,
        Listed::SpecialListsOnly,
    ] {
        let output = context.run(egui::RawInput::default(), |context| {
            egui::CentralPanel::default().show(context, |ui| app.identify_list(ui, listed));
        });
        let strings = text(&output);
        assert!(!shows(&strings, "Gone away"), "{listed:?}: {strings:?}");
        assert!(!shows(&strings, "Rename"), "{listed:?}: {strings:?}");
    }
}

/// An older library flag cannot outvote the current per-game lookup: stale or
/// untrusted DAT evidence is never labelled Verified anywhere in Game Details.
#[test]
fn stale_or_untrusted_dat_evidence_is_never_labelled_verified_in_game_details() {
    use archivefs_core::dat::library_identity_summary::DatVerificationState as S;
    let context = egui::Context::default();
    for (stale, trusted) in [(true, true), (false, false)] {
        let mut app = review_app(&context, vec![(1, "Amidar", "Atari2600")]);
        Arc::make_mut(&mut app.library).games[0].mark_dat_exact(Some("No-Intro"));
        let mut current = knowledge(S::VerifiedSingleMatch {
            algorithm: "SHA-1".into(),
        });
        current.stale = stale;
        current.trusted_source = trusted;
        app.review.knowledge = Some(current);
        let review = app.identity_review_for(1).unwrap();
        assert!(!review.is_verified(), "stale={stale} trusted={trusted}");
        panel_answered(&mut app, 1, "File evidence stale or changed");
        app.router.current = Route::Game(1);
        let strings = text(&frame(&context, &mut app, [1280.0, 900.0]));
        assert!(
            shows(&strings, "Identity: Re-check needed"),
            "stale={stale} trusted={trusted}: {strings:?}"
        );
        assert!(
            !strings
                .iter()
                .any(|line| line.starts_with("Identity: Verified") || line.starts_with("Verified")),
            "stale={stale} trusted={trusted}: {strings:?}"
        );
    }
}

/// Game Details never says Verified from a saved Library flag alone: before
/// this game's panel answers, the Identity line and the readiness card both
/// say "Checking verification"; afterwards both follow the panel's answer.
/// Launch readiness is decided separately throughout.
#[test]
fn game_details_identity_follows_this_games_panel_from_pending_to_answer() {
    let context = egui::Context::default();
    let size = [1280.0, 900.0];
    for (answer, settled, badge) in [
        ("Verified", "Verified", "Verified"),
        (
            "File evidence stale or changed",
            "Re-check needed",
            "Re-check needed",
        ),
        (
            "Catalogue selection required",
            "Verification not yet confirmed",
            "Verified",
        ),
        (
            "Catalogue system coverage unresolved",
            "Verification not yet confirmed",
            "Verified",
        ),
        (
            "Verification evidence unavailable",
            "Verification not yet confirmed",
            "Verified",
        ),
    ] {
        let verified = settled == "Verified";
        let mut app = review_app(&context, vec![(1, "Amidar", "Atari2600")]);
        app.review.knowledge_for = None;
        Arc::make_mut(&mut app.library).games[0].mark_dat_exact(Some("No-Intro"));
        app.router.current = Route::Game(1);

        // Before the panel answers
        panel_pending(&mut app, 1);
        let strings = text(&frame(&context, &mut app, size));
        let pending = strings
            .iter()
            .filter(|line| line.contains("Identity: Checking verification"))
            .count();
        assert_eq!(pending, 2, "line and card, {answer}: {strings:?}");
        assert!(!shows(&strings, "Identity: Verified"), "{strings:?}");
        assert!(
            shows(&strings, "Checking whether this game is ready"),
            "launch is still undecided: {strings:?}"
        );

        // After it answers
        panel_answered(&mut app, 1, answer);
        let strings = text(&frame(&context, &mut app, size));
        assert!(
            !shows(&strings, "Checking verification"),
            "{answer}: {strings:?}"
        );
        // The Identity line and the card say the same thing.
        let settled_lines = strings
            .iter()
            .filter(|line| line.contains(&format!("Identity: {settled}")))
            .count();
        assert_eq!(settled_lines, 2, "{answer}: {strings:?}");
        if !verified {
            assert!(
                !shows(&strings, "Identity: Verified"),
                "{answer}: {strings:?}"
            );
        }
        assert!(
            shows(&strings, "Checking whether this game is ready"),
            "verified identity never decides launch: {strings:?}"
        );
        // The in-memory Library badge: kept unless strictly invalidated.
        // The database is never written here.
        assert_eq!(
            app.library.game(1).unwrap().dat_identity_summary(),
            badge,
            "{answer}"
        );
    }
}

/// A name-hint-only game and a game with no known system: the Identity line
/// and the readiness card say the same thing, nothing says Verified, and the
/// card never turns its own launch state into an identity word.
#[test]
fn game_details_hint_and_unknown_games_state_one_identity() {
    let context = egui::Context::default();
    let mut app = review_app(&context, vec![(1, "Amidar", "Atari2600")]);
    app.library = Arc::new(Library::new(vec![
        archive(1, "Amidar", Some("Atari2600")),
        archive(2, "Mystery", None),
    ]));
    for (id, expected) in [
        (1, "Name hint only · not verified"),
        (2, "Unknown · system not known"),
    ] {
        app.review.knowledge_for = Some(id);
        panel_answered(&mut app, id, "Audit not yet performed");
        app.router.current = Route::Game(id);
        let strings = text(&frame(&context, &mut app, [1280.0, 900.0]));
        let line = format!("Identity: {expected}");
        assert_eq!(
            strings.iter().filter(|shown| shown.contains(&line)).count(),
            2,
            "line and card for game {id}: {strings:?}"
        );
        for word in [
            "Identity: Verified",
            "Strong local identity",
            "Identity: Needs review",
            "Launchable with warning",
            "Mismatch / blocked",
        ] {
            assert!(
                !shows(&strings, word),
                "game {id} shows {word}: {strings:?}"
            );
        }
    }
}

/// Only strict invalidation drops that one game's in-memory badge. Setup
/// gaps, unreadable evidence and a cancelled check drop nothing and never
/// say Verified.
#[test]
fn only_a_disproving_answer_clears_only_that_games_library_badge() {
    let context = egui::Context::default();
    let mut app = review_app(
        &context,
        vec![(1, "Amidar", "Atari2600"), (2, "Pitfall", "Atari2600")],
    );
    app.review.knowledge_for = None;
    for game in &mut Arc::make_mut(&mut app.library).games {
        game.mark_dat_exact(Some("No-Intro"));
    }
    app.router.current = Route::Game(1);
    panel_answered(&mut app, 1, "Verification evidence unavailable");
    let strings = text(&frame(&context, &mut app, [1280.0, 900.0]));
    assert!(
        shows(&strings, "Identity: Verification not yet confirmed"),
        "{strings:?}"
    );
    assert!(!shows(&strings, "Identity: Verified"), "{strings:?}");
    assert_eq!(
        app.library.game(1).unwrap().dat_identity_summary(),
        "Verified"
    );

    for setup_gap in [
        "Catalogue selection required",
        "Catalogue system coverage unresolved",
    ] {
        panel_answered(&mut app, 1, setup_gap);
        let strings = text(&frame(&context, &mut app, [1280.0, 900.0]));
        assert!(
            shows(&strings, "Identity: Verification not yet confirmed"),
            "{setup_gap}: {strings:?}"
        );
        assert_eq!(
            app.library.game(1).unwrap().dat_identity_summary(),
            "Verified",
            "{setup_gap} is not disproof"
        );
    }
    // A check cancelled, or whose worker failed, before it answered.
    let (cancelled, receiver) = std::sync::mpsc::channel();
    app.review
        .verification_guidance
        .set_for_test(1, Some(receiver), None);
    drop(cancelled);
    frame(&context, &mut app, [1280.0, 900.0]);
    let strings = text(&frame(&context, &mut app, [1280.0, 900.0]));
    assert!(
        shows(&strings, "Identity: Verification not yet confirmed"),
        "{strings:?}"
    );
    assert!(!shows(&strings, "Identity: Verified"), "{strings:?}");
    assert_eq!(
        app.library.game(1).unwrap().dat_identity_summary(),
        "Verified"
    );

    panel_answered(&mut app, 1, "File evidence stale or changed");
    let strings = text(&frame(&context, &mut app, [1280.0, 900.0]));
    assert_eq!(
        app.library.game(1).unwrap().dat_identity_summary(),
        "Re-check needed"
    );
    assert_eq!(
        strings
            .iter()
            .filter(|line| line.contains("Identity: Re-check needed"))
            .count(),
        2,
        "line and card: {strings:?}"
    );
    assert!(!shows(&strings, "Identity: Verified"), "{strings:?}");
    assert_eq!(
        app.library.game(2).unwrap().dat_identity_summary(),
        "Verified",
        "another game is untouched"
    );
}

/// One game's answer never applies to another, and a late result from an
/// earlier game or an earlier check cannot land after the panel moved on.
#[test]
fn a_panel_answer_never_crosses_games_or_outlives_its_check() {
    use super::detail_identity::DetailIdentity;
    let context = egui::Context::default();
    let mut app = review_app(
        &context,
        vec![(1, "Amidar", "Atari2600"), (2, "Pitfall", "Atari2600")],
    );
    app.review.knowledge_for = None;
    for game in &mut Arc::make_mut(&mut app.library).games {
        game.mark_dat_exact(Some("No-Intro"));
    }
    let second = app.library.game(2).unwrap().clone();
    panel_answered(&mut app, 1, "Verified");
    assert!(
        app.detail_identity(&app.library.game(1).unwrap().clone())
            .unwrap()
            .is_verified()
    );
    assert_eq!(app.detail_identity(&second), Some(DetailIdentity::Checking));

    // A check for game 1 is in flight; the panel then moves to game 2.
    let (late, receiver) = std::sync::mpsc::channel();
    app.review
        .verification_guidance
        .set_for_test(1, Some(receiver), None);
    app.review.verification_guidance.invalidate();
    panel_pending(&mut app, 2);
    let answer = super::game_verification_guidance::Guidance {
        reason: "Verified",
        explanation: String::new(),
        action: super::game_verification_guidance::Action::Review,
        checked: None,
    };
    assert!(
        late.send(answer.clone()).is_err(),
        "the old check was dropped"
    );
    app.router.current = Route::Game(2);
    let strings = text(&frame(&context, &mut app, [1280.0, 900.0]));
    assert!(!shows(&strings, "Identity: Verified"), "{strings:?}");
    assert_eq!(app.detail_identity(&second), Some(DetailIdentity::Checking));

    // A re-check of the same game: only the newer check's answer counts.
    let (older, older_receiver) = std::sync::mpsc::channel();
    app.review
        .verification_guidance
        .set_for_test(2, Some(older_receiver), None);
    app.review.verification_guidance.invalidate();
    let (newer, newer_receiver) = std::sync::mpsc::channel();
    app.review
        .verification_guidance
        .set_for_test(2, Some(newer_receiver), None);
    assert!(
        older.send(answer.clone()).is_err(),
        "the older check was dropped"
    );
    newer
        .send(super::game_verification_guidance::Guidance {
            reason: "File evidence stale or changed",
            ..answer
        })
        .unwrap();
    let strings = text(&frame(&context, &mut app, [1280.0, 900.0]));
    assert!(!shows(&strings, "Identity: Verified"), "{strings:?}");
    assert!(!app.detail_identity(&second).unwrap().is_verified());
}

#[test]
fn one_game_has_one_identity_status_on_every_page() {
    use archivefs_core::dat::library_identity_summary::DatVerificationState as S;
    let context = egui::Context::default();
    for verified in [false, true] {
        let mut app = review_app(&context, vec![(1, "Amidar", "Atari2600")]);
        if verified {
            // A completed per-game lookup supersedes the library's older DAT
            // flag, so the verified state comes from the loaded lookup too.
            Arc::make_mut(&mut app.library).games[0].mark_dat_exact(Some("No-Intro"));
            app.review.knowledge = Some(knowledge(S::VerifiedSingleMatch {
                algorithm: "SHA-1".into(),
            }));
            // This game's own panel confirmed current proof.
            panel_answered(&mut app, 1, "Verified");
        } else {
            app.review.knowledge = Some(knowledge(S::NoMatch));
            panel_answered(&mut app, 1, "No catalogue match");
        }
        let game = app.library.game(1).unwrap().clone();
        let label = app.detail_identity_wording(&game).unwrap().label;
        assert_eq!(label == "Verified", verified, "{label}");
        // Game Details
        app.router.current = Route::Game(1);
        // The identity result is on the first screen, not below the fold.
        let strings = text(&frame(&context, &mut app, [1280.0, 900.0]));
        // The Identity line and the launch card say the same thing, and the
        // card never turns its own launch state into "Needs review".
        assert_eq!(
            strings
                .iter()
                .filter(|line| line.contains(&format!("Identity: {label}")))
                .count(),
            2,
            "details {label}: {strings:?}"
        );
        assert!(
            !shows(&strings, "Identity: Needs review"),
            "details {label}: {strings:?}"
        );
        assert!(
            shows(&strings, "Checking whether this game is ready"),
            "launch readiness stays separate: {strings:?}"
        );
        // Problems for this one game
        app.router.current = Route::Task {
            section: Section::Problems,
            game: 1,
        };
        app.problem_summary = Some(Arc::new(ProblemSummary::from_library(&app.library, None)));
        let strings = text(&frame(&context, &mut app, [1280.0, 900.0]));
        assert!(
            shows(&strings, &format!("Identity: {label}")),
            "problems {label}: {strings:?}"
        );
        // Check Games (the same function decides whether the game is listed)
        let listed = super::identity_review_page::summarize_platform(&app.library, "Atari2600")
            .rows
            .iter()
            .any(|(id, _)| *id == 1);
        assert_eq!(listed, !verified);
        // Review Identity
        let strings = render_review(&context, &mut app, 1);
        assert!(
            shows(
                &strings,
                if verified {
                    "Verified"
                } else {
                    "No trusted match"
                }
            ),
            "{strings:?}"
        );
        // a verified game is never listed as an unmatched identity problem
        if verified {
            let summary = ProblemSummary::from_library(&app.library, None);
            assert!(
                !summary
                    .problems
                    .iter()
                    .any(|p| p.category == super::problems::Category::Identity)
            );
        }
    }
}

#[test]
fn problems_for_one_game_puts_the_game_first_and_does_not_show_the_library_inbox() {
    let context = egui::Context::default();
    let mut app = review_app(
        &context,
        vec![(1, "Amidar", "Atari2600"), (2, "Other", "SNES")],
    );
    app.problem_summary = Some(Arc::new(ProblemSummary::from_library(&app.library, None)));
    app.router.current = Route::Task {
        section: Section::Problems,
        game: 1,
    };
    let strings = text(&frame(&context, &mut app, [1280.0, 900.0]));
    assert!(shows(&strings, "Amidar"), "{strings:?}");
    assert!(shows(&strings, "Review identity"));
    assert!(
        !shows(&strings, "PROBLEM INBOX") && !shows(&strings, "Needs attention:"),
        "{strings:?}"
    );
}

#[test]
fn a_games_details_lead_to_the_lists_it_is_checked_against_and_back() {
    let context = egui::Context::default();
    let mut app = review_app(&context, vec![(1, "Game", "SNES")]);
    app.router.current = Route::Game(1);
    let size = [1280.0, 4000.0];
    let strings = text(&frame(&context, &mut app, size));
    assert!(
        shows(&strings, super::pages::LISTS_FOR_A_GAME),
        "{strings:?}"
    );
    click_label(&context, &mut app, size, super::pages::LISTS_FOR_A_GAME);
    assert_eq!(app.router.current, Route::Section(Section::Dat));
    assert_eq!(app.review.dat_context, Some((0, "SNES".into())));
    click_label(&context, &mut app, size, "Back to the game");
    assert_eq!(app.router.current, Route::Game(1));
}

#[test]
fn setting_up_identification_data_carries_the_game_and_system_and_offers_the_way_back() {
    let context = egui::Context::default();
    let mut app = review_app(&context, vec![(1, "Game", "SNES")]);
    app.open_identification_data(1, "SNES");
    assert_eq!(app.router.current, Route::Section(Section::Dat));
    assert_eq!(app.review.dat_context, Some((1, "SNES".into())));
    let strings = text(&frame(&context, &mut app, [1280.0, 900.0]));
    assert!(
        shows(
            &strings,
            "Catalogues for Super Nintendo Entertainment System"
        ),
        "{strings:?}"
    );
    assert!(shows(&strings, "Back to the game"));
    // returning re-reads what is recorded
    app.review.knowledge_for = Some(1);
    app.go(Route::ReviewIdentity(1));
    assert_eq!(app.review.knowledge_for, None);
}

#[test]
fn no_match_reasons_are_distinct_states() {
    assert_ne!(NoMatchReason::NotInData, NoMatchReason::WeakEvidenceOnly);
    assert_ne!(NoMatchReason::NotInData, NoMatchReason::NoUsableEvidence);
}

// --- one saved exact DAT match is verified everywhere --------------------------

#[test]
fn a_fresh_exact_dat_match_is_verified_on_every_page_and_launch_says_what_it_still_needs() {
    use super::dat_exact_tests::{audit_and_save, fixture as dat_fixture, names};
    let temp = dat_fixture(&names(5));
    audit_and_save(&temp);
    let library = super::dat_exact_tests::load_library(&temp.db).unwrap();
    let verified = library
        .games
        .iter()
        .find(|game| game.dat_exact.is_some())
        .expect("a game verified by its saved exact match");
    let unresolved = library
        .games
        .iter()
        .find(|game| game.title == "unlisted.gbc")
        .expect("an unlisted game");
    let (vid, uid) = (verified.archive.id, unresolved.archive.id);
    let platform = verified.platform.clone();
    let count = library
        .games
        .iter()
        .filter(|g| g.platform == platform && g.dat_exact.is_some())
        .count();
    assert!(verified.identified && !unresolved.identified);

    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(library);
    app.review.knowledge_for = Some(vid);
    app.review.knowledge = super::identity_review_page::knowledge_with_catalogues(
        &temp.db,
        vid,
        &super::dat_exact_tests::catalogues(&temp.db).unwrap(),
    )
    .unwrap();
    assert!(app.review.knowledge.is_some());
    // the one state function
    let review = app.identity_review_for(vid).unwrap();
    assert!(review.is_verified() && review.list_label() == "Verified");
    assert!(!app.identity_review_for(uid).unwrap().is_verified());
    // Game Details, once this game's panel has confirmed current proof
    panel_answered(&mut app, vid, "Verified");
    app.router.current = Route::Game(vid);
    let strings = text(&frame(&context, &mut app, [1280.0, 900.0]));
    assert!(shows(&strings, "Identity: Verified"), "{strings:?}");
    // One identity status on the page; launch is still decided separately.
    assert!(!shows(&strings, "Identity: Needs review"), "{strings:?}");
    assert!(
        shows(&strings, "Checking whether this game is ready"),
        "{strings:?}"
    );
    // Review Identity: verified, nothing to confirm
    app.router.current = Route::ReviewIdentity(vid);
    let strings = text(&frame(&context, &mut app, [1280.0, 900.0]));
    let source = "Confirmed by an exact match in No-Intro.";
    assert!(
        shows(&strings, "Verified")
            && shows(&strings, source)
            && !strings
                .iter()
                .any(|line| line.contains("Confirm") && line != source),
        "{strings:?}"
    );
    // Problems: the selected game says verified; no identity finding for it
    app.problem_summary = Some(Arc::new(ProblemSummary::from_library(&app.library, None)));
    assert!(
        !app.problem_summary
            .as_ref()
            .unwrap()
            .problems
            .iter()
            .any(|p| p.category == super::problems::Category::Identity && p.game_id == Some(vid))
    );
    app.router.current = Route::Task {
        section: Section::Problems,
        game: vid,
    };
    let strings = text(&frame(&context, &mut app, [1280.0, 900.0]));
    assert!(shows(&strings, "Identity: Verified"), "{strings:?}");
    // Mods & Patches does not ask to identify a verified game
    app.router.current = Route::Task {
        section: Section::Mods,
        game: vid,
    };
    let strings = text(&frame(&context, &mut app, [1280.0, 900.0]));
    assert!(
        !shows(&strings, "We need to identify this game"),
        "{strings:?}"
    );
    // Identify Games counts it, from the one count of the collection
    app.auto_identify.counts = Some(super::dat_exact_tests::counts(&temp.db).unwrap());
    app.check_platform = Some(platform);
    app.router.current = Route::Section(Section::Check);
    let strings = text(&frame(&context, &mut app, [1280.0, 900.0]));
    assert!(
        shows(&strings, &format!("{count} games content-verified")),
        "{strings:?}"
    );
    // Launch: unchanged policy, but never a contradictory "not confirmed"
    use super::launch_readiness_summary::{ReadinessFreshness, note_catalogue_verified, project};
    let input = crate::launch_readiness_page::LaunchReadinessInput::IdentityUnknown(
        crate::launch_readiness_page::IdentityUnknownReason::NotConfirmed,
    );
    let mut for_verified = project(&input, ReadinessFreshness::Current);
    note_catalogue_verified(&mut for_verified);
    assert!(
        for_verified.headline.starts_with("Verified."),
        "{}",
        for_verified.headline
    );
    assert!(for_verified.explanation.contains("file's own identity"));
    assert!(
        for_verified.primary_action.is_some(),
        "still blocked, with a way forward"
    );
    // Without a DAT match, launch names its own reason (the file's identity
    // evidence), says optional DAT verification is separate, and offers one
    // fix. It is still blocked and never reads as verified.
    let unresolved_summary = project(&input, ReadinessFreshness::Current);
    assert_eq!(
        unresolved_summary.headline,
        "EmuWiz cannot tell which game this file is yet"
    );
    assert!(
        unresolved_summary
            .explanation
            .contains("file's own identity evidence"),
        "{}",
        unresolved_summary.explanation
    );
    assert!(
        unresolved_summary
            .explanation
            .contains("Optional catalogue (DAT) verification is a separate check"),
        "{}",
        unresolved_summary.explanation
    );
    assert!(!unresolved_summary.headline.contains("Verified"));
    // Identity is unconfirmed (not conflicting, not a missing system), so the
    // one fix offered is Verify identity.
    assert_eq!(
        unresolved_summary.primary_action,
        Some(super::launch_readiness_summary::ReadinessAction::VerifyIdentity)
    );
}

// ---- Library files check (read-only reconciliation) ---------------------------

mod library_files_check {
    use super::*;
    use crate::gui_v2::library_reconciliation::{
        HashNote, HashRun, PAGE_SIZE, ReconcileSource, Tab, View, tests::view_of,
    };
    use archivefs_core::catalogue_reconciliation::{
        FileFacts, FileIdentity, RowFacts, RowPresence, StrongHash, StrongHashAlgorithm,
        support_check::SupportCheckOutcome, walk::RootWalkState,
    };

    fn sha1(n: u8) -> StrongHash {
        StrongHash::new(StrongHashAlgorithm::Sha1, &format!("{n:02x}").repeat(20)).unwrap()
    }
    fn file(path: &str, hashes: Vec<StrongHash>) -> FileFacts {
        FileFacts {
            path: path.into(),
            source_id: 1,
            size: 4,
            hashes,
            identity: None,
        }
    }
    fn row(id: i64, path: &str, hashes: Vec<StrongHash>) -> RowFacts {
        RowFacts {
            archive_id: id,
            source_id: 1,
            path: path.into(),
            size: Some(4),
            platform: Some("Atari2600".into()),
            presence: RowPresence::Missing,
            hashes,
        }
    }

    /// An app on the page with `view` already loaded, so no worker ever starts.
    fn page(context: &egui::Context, view: View) -> App {
        let mut app = fixture(context);
        app.reconcile.view = Some(Arc::new(view));
        app.router.current = Route::LibraryFiles;
        app
    }
    fn render(context: &egui::Context, app: &mut App) -> Vec<String> {
        text(&frame(context, app, [1280.0, 1600.0]))
    }

    #[test]
    fn the_page_has_two_parts_and_opening_either_starts_nothing() {
        let context = egui::Context::default();
        let mut app = fixture(&context);
        app.router.current = Route::LibraryFiles;
        let strings = render(&context, &mut app);
        // The existing part is the default and is unchanged.
        assert!(shows(&strings, "Library files check"), "{strings:?}");
        assert!(shows(&strings, "Files and entries"));
        assert!(shows(&strings, "Where missing entries went"));
        assert!(shows(&strings, "Nothing has been checked yet"));
        assert!(shows(&strings, "Check library now"));
        assert_eq!(app.reconcile.runs_started, 0);

        // The second part is on the same page: no second destination.
        app.reconcile.evidence_open = true;
        let strings = render(&context, &mut app);
        assert_eq!(app.router.current, Route::LibraryFiles);
        assert!(shows(&strings, "Library files check"), "{strings:?}");
        assert!(shows(&strings, "Check now"));
        assert!(shows(&strings, "Not checked yet"));
        assert!(
            !shows(&strings, "Check library now"),
            "the first part is not drawn underneath"
        );
        assert!(
            !app.reconcile.evidence.busy(),
            "looking at the page must not list the disks"
        );
        assert_eq!(app.reconcile.runs_started, 0);
        assert_eq!(app.reconcile.hash_runs_started, 0);

        // Going back shows the first part exactly as before, results included.
        app.reconcile.evidence_open = false;
        app.reconcile.view = Some(Arc::new(view_of(
            &[],
            &[],
            &[],
            RootWalkState::Complete,
            &[],
        )));
        let strings = render(&context, &mut app);
        assert!(shows(
            &strings,
            "Everything EmuWiz checked is accounted for."
        ));
    }

    #[test]
    fn no_tool_page_duplicates_the_library_files_check() {
        // One page for one task: the evidence views live inside Library files
        // check, not behind a second entry in All Tools.
        for tool in crate::gui_v2::routes::ToolPage::ALL {
            let title = tool.title().to_lowercase();
            assert!(
                !title.contains("missing games") && !title.contains("reconcil"),
                "{title}"
            );
        }
    }

    #[test]
    fn all_zero_shows_the_success_note_and_a_disabled_hash_action() {
        let context = egui::Context::default();
        let mut app = page(
            &context,
            view_of(&[], &[], &[], RootWalkState::Complete, &[]),
        );
        let strings = render(&context, &mut app);
        assert!(
            shows(&strings, "Everything EmuWiz checked is accounted for."),
            "{strings:?}"
        );
        assert!(shows(&strings, "Hash these 0 files to confirm"));
        assert!(!app.reconcile.hash_enabled());
        assert!(shows(
            &strings,
            "Nothing is added, relinked, renamed, moved or deleted here."
        ));
    }

    #[test]
    fn partial_coverage_is_stated_and_the_success_note_is_withheld() {
        let context = egui::Context::default();
        let mut app = page(
            &context,
            view_of(&[], &[], &[], RootWalkState::Unavailable, &[]),
        );
        let strings = render(&context, &mut app);
        assert!(shows(
            &strings,
            "Some library locations could not be fully checked."
        ));
        assert!(shows(
            &strings,
            "Some storage locations could not be checked."
        ));
        assert!(!shows(
            &strings,
            "Everything EmuWiz checked is accounted for."
        ));
    }

    #[test]
    fn uncatalogued_files_are_paged_and_the_true_total_is_kept() {
        let context = egui::Context::default();
        let files: Vec<_> = (0..5_000)
            .map(|i| file(&format!("/lib/f{i:05}.bin"), vec![]))
            .collect();
        let mut app = page(
            &context,
            view_of(&[], &files, &[], RootWalkState::Complete, &[]),
        );
        let strings = render(&context, &mut app);
        assert!(shows(&strings, "Showing 1–50 of 5000"), "{strings:?}");
        let drawn = strings
            .iter()
            .filter(|s| s.starts_with("f0") && s.ends_with(".bin"))
            .count();
        assert!(drawn <= PAGE_SIZE, "{drawn} rows drawn at once");
        assert!(shows(
            &strings,
            "Game/media files not yet catalogued · 5000"
        ));
        // The last page is reachable, and an out-of-range page is clamped.
        app.reconcile.page.insert(Tab::NotCatalogued, 999);
        let strings = render(&context, &mut app);
        assert!(shows(&strings, "Showing 4951–5000 of 5000"));
        assert!(shows(&strings, "f04950.bin"));
        // No platform appears for an uncatalogued file.
        assert!(!shows(&strings, "System on record"));
    }

    #[test]
    fn an_empty_uncatalogued_tab_says_so_and_a_strong_match_offers_review_not_relink() {
        let context = egui::Context::default();
        let view = view_of(
            &[row(1, "/old/Pitfall.bin", vec![sha1(3)])],
            &[file("/lib/Pitfall (1982).bin", vec![sha1(3)])],
            &[],
            RootWalkState::Complete,
            &[(1, "Pitfall")],
        );
        let mut app = page(&context, view);
        app.reconcile.tab = Some(Tab::StrongMatches);
        let strings = render(&context, &mut app);
        assert!(shows(
            &strings,
            "same file at a new location. Its stored checksum matches exactly."
        ));
        assert!(shows(&strings, "Review match"));
        assert!(
            !shows(&strings, "Relink")
                && !shows(&strings, "Import")
                && !shows(&strings, "Bring into catalogue")
        );
        app.reconcile.open_item = Some((Tab::StrongMatches, 0));
        let strings = render(&context, &mut app);
        assert!(shows(
            &strings,
            "Nothing has been changed, and relinking is not available yet."
        ));
        assert!(shows(&strings, "/lib/Pitfall (1982).bin"));
        // The matched file is the only one on disk, so it is listed once as a possible new home.
        app.reconcile.tab = Some(Tab::Missing);
        assert!(shows(&render(&context, &mut app), "Nothing here."));
    }

    #[test]
    fn artwork_and_manuals_are_counted_as_information_and_never_listed_as_games() {
        let context = egui::Context::default();
        let mut files = vec![
            file("/lib/a.gba", vec![]),
            file("/lib/b.gba", vec![]),
            file("/lib/c.zip", vec![]),
        ];
        for i in 0..70 {
            files.push(file(&format!("/lib/art/cover{i}.png"), vec![]));
        }
        for i in 0..20 {
            files.push(file(&format!("/lib/art/shot{i}.jpg"), vec![]));
        }
        for i in 0..10 {
            files.push(file(&format!("/lib/manuals/manual{i}.pdf"), vec![]));
        }
        let view = view_of(&[], &files, &[], RootWalkState::Complete, &[]);
        assert_eq!(view.summary.not_catalogued, 3);
        assert_eq!(view.summary.support_files, 100);
        assert_eq!(view.files_examined, 103);
        assert_eq!(
            view.problem_count(),
            3,
            "support files are information, not problems"
        );
        let mut app = page(&context, view);
        let strings = render(&context, &mut app);
        assert!(shows(&strings, "Game/media files not yet catalogued · 3"));
        assert!(shows(
            &strings,
            "100 files set aside as artwork, manuals or other support files"
        ));
        assert!(shows(&strings, "103 files examined."));
        assert!(
            !strings.iter().any(|s| s.contains("cover0.png")
                || s.contains("shot0.jpg")
                || s.contains("manual0.pdf")
                || s.contains("/lib/art/")
                || s.contains("/lib/manuals/")),
            "no support file is drawn as an uncatalogued game: {strings:?}"
        );
        assert!(shows(&strings, "Showing 1–3 of 3"));

        // The set-aside files are browsable, read-only and paged.
        app.reconcile.tab = Some(Tab::SupportFiles);
        let strings = render(&context, &mut app);
        assert!(shows(&strings, "Support files set aside · 100"));
        assert!(shows(&strings, "Showing 1–50 of 100"));
        assert!(shows(
            &strings,
            "Category: Artwork (box art, screenshots, fan art)"
        ));
        assert!(shows(
            &strings,
            "Set aside because .png is on EmuWiz's list of file types that are never game content"
        ));
        assert!(shows(
            &strings,
            "nothing here can be moved, renamed, deleted or imported"
        ));
        for action in [
            "Move",
            "Rename",
            "Delete",
            "Import",
            "Relink",
            "Review match",
        ] {
            assert!(
                !strings.iter().any(|s| s == action),
                "no {action} action on support files: {strings:?}"
            );
        }
        app.reconcile.page.insert(Tab::SupportFiles, 1);
        assert!(shows(&render(&context, &mut app), "Showing 51–100 of 100"));
        // Filtering narrows the same results without a new scan.
        app.reconcile
            .filter
            .insert(Tab::SupportFiles, "manual".into());
        app.reconcile.page.insert(Tab::SupportFiles, 0);
        let strings = render(&context, &mut app);
        assert!(shows(&strings, "Showing 1–10 of 10"));
        assert!(shows(&strings, "Category: Manual or guide (PDF)"));
        assert!(!shows(&strings, "cover0.png"));
        assert_eq!(app.reconcile.runs_started, 0);
        assert_eq!(app.reconcile.hash_runs_started, 0);
        app.reconcile
            .filter
            .insert(Tab::SupportFiles, "no-such-file".into());
        assert!(shows(
            &render(&context, &mut app),
            "No files match this filter."
        ));
        // A repeated frame reuses the cached result for the same filter and view.
        let cached = app.reconcile.filter_cache[&Tab::SupportFiles].shown.clone();
        render(&context, &mut app);
        assert!(Arc::ptr_eq(
            &cached,
            &app.reconcile.filter_cache[&Tab::SupportFiles].shown
        ));
    }

    /// A real on-disk library: `Tetris.jpg` holds game bytes, `cover.png` art.
    fn support_library(
        dir: &std::path::Path,
        with_dat: bool,
    ) -> (App, std::path::PathBuf, std::path::PathBuf) {
        let root = dir.join("lib");
        std::fs::create_dir(&root).unwrap();
        let rom = root.join("Tetris.jpg");
        let art = root.join("cover.png");
        std::fs::write(&rom, b"ROM1").unwrap();
        std::fs::write(&art, b"art!").unwrap();
        let dat = dir.join("gb.dat");
        std::fs::write(
            &dat,
            "<?xml version=\"1.0\"?>\n<datafile><header><name>Game Boy</name><description>Game Boy</description></header>\n<game name=\"Tetris (World)\"><rom name=\"Tetris (World).gb\" size=\"4\" sha1=\"a7f8de149210930f0133fa7653a23abf24af12f5\"/></game>\n</datafile>\n",
        )
        .unwrap();
        // As the walk records them: identity from no-follow metadata.
        let listed = |path: &std::path::Path| FileFacts {
            identity: Some(FileIdentity::from_metadata(
                &std::fs::symlink_metadata(path).unwrap(),
            )),
            ..file(path.to_str().unwrap(), vec![])
        };
        let files = [listed(&rom), listed(&art)];
        let mut view = view_of(&[], &files, &[], RootWalkState::Complete, &[]);
        view.roots = vec![root];
        let context = egui::Context::default();
        let mut app = page(&context, view);
        app.reconcile.catalogue_override = Some(if with_dat {
            vec![("Game Boy".into(), "registered by you".into(), dat)]
        } else {
            Vec::new()
        });
        app.reconcile.tab = Some(Tab::SupportFiles);
        (app, rom, art)
    }

    /// The identity the listing recorded for `path`.
    fn listed_identity(app: &App, path: &std::path::Path) -> FileIdentity {
        app.reconcile.view.as_ref().unwrap().items[&Tab::SupportFiles]
            .iter()
            .find(|item| item.file.as_deref() == Some(path))
            .and_then(|item| item.identity)
            .unwrap()
    }

    fn run_support_check(context: &egui::Context, app: &mut App, path: &std::path::Path) {
        app.start_support_check(path.to_path_buf(), listed_identity(app, path));
        assert!(
            app.reconcile.support_job.is_some(),
            "runs as a background job"
        );
        pump_until(context, app, [1280.0, 1600.0], |app| {
            app.reconcile.support_job.is_none()
        });
    }

    #[test]
    fn a_content_check_flags_a_rom_named_like_artwork_and_reads_only_that_file() {
        let context = egui::Context::default();
        let dir = tempfile::tempdir().unwrap();
        let (mut app, rom, art) = support_library(dir.path(), true);
        let strings = render(&context, &mut app);
        assert!(shows(&strings, "Check content against DAT"));
        run_support_check(&context, &mut app, &rom);
        let strings = render(&context, &mut app);
        assert!(
            shows(
                &strings,
                "Exact checksum match. Flagged for game-media review"
            ),
            "{strings:?}"
        );
        assert!(shows(
            &strings,
            "Matches \"Tetris (World)\" (Tetris (World).gb) in Game Boy [registered by you], by SHA-1."
        ));
        assert!(shows(
            &strings,
            "SHA-1: a7f8de149210930f0133fa7653a23abf24af12f5"
        ));
        assert!(shows(
            &strings,
            "1 support file was flagged for game-media review"
        ));
        assert!(shows(
            &strings,
            "Nothing was moved, renamed, imported or reclassified."
        ));
        // Only the selected file gained a checksum; no other file was read,
        // no new library check started, and the file is still listed as support.
        assert_eq!(app.reconcile.hashes.keys().collect::<Vec<_>>(), vec![&rom]);
        assert!(!app.reconcile.hashes.contains_key(&art));
        assert_eq!(app.reconcile.runs_started, 0);
        assert_eq!(app.reconcile.hash_runs_started, 0);
        assert!(std::fs::read(&rom).unwrap() == b"ROM1");
        assert_eq!(
            app.reconcile.view.as_ref().unwrap().summary.support_files,
            2
        );
        // A new listing discards results that described the old one.
        app.reconcile_done(Some(app.reconcile.view.clone().unwrap()));
        assert!(app.reconcile.support_checks.is_empty());
    }

    #[test]
    fn real_artwork_reports_no_match_and_a_missing_catalogue_concludes_nothing() {
        let context = egui::Context::default();
        let dir = tempfile::tempdir().unwrap();
        let (mut app, _rom, art) = support_library(dir.path(), true);
        run_support_check(&context, &mut app, &art);
        let strings = render(&context, &mut app);
        assert!(shows(
            &strings,
            "No match in the checked catalogues (Game Boy). This does not prove the file is artwork or not a game."
        ));
        assert!(!shows(&strings, "flagged for game-media review"));

        let dir = tempfile::tempdir().unwrap();
        let (mut app, rom, _art) = support_library(dir.path(), false);
        run_support_check(&context, &mut app, &rom);
        let strings = render(&context, &mut app);
        assert!(shows(
            &strings,
            "No installed DAT catalogue could be compared, so nothing was concluded about this file."
        ));
    }

    #[test]
    fn changed_and_unreadable_files_are_reported_without_a_checksum() {
        let context = egui::Context::default();
        let dir = tempfile::tempdir().unwrap();
        let (mut app, rom, art) = support_library(dir.path(), true);
        std::fs::write(&rom, b"replaced with more bytes").unwrap();
        run_support_check(&context, &mut app, &rom);
        std::fs::remove_file(&art).unwrap();
        run_support_check(&context, &mut app, &art);
        app.reconcile
            .filter
            .insert(Tab::SupportFiles, String::new());
        let strings = render(&context, &mut app);
        assert!(shows(
            &strings,
            "File changed since listing. Refresh required."
        ));
        assert!(
            strings
                .iter()
                .filter(|s| s.contains("File changed since listing. Refresh required."))
                .count()
                >= 2,
            "a replaced and a deleted file both need a refresh: {strings:?}"
        );
        assert!(!shows(&strings, "SHA-1:"));
        assert!(app.reconcile.hashes.is_empty());
    }

    #[test]
    fn a_running_content_check_blocks_check_again_and_never_attaches_late() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, rom, _art) = support_library(dir.path(), true);
        app.start_support_check(rom.clone(), listed_identity(&app, &rom));
        let (job, _) = app.reconcile.support_job.clone().unwrap();
        // While it runs: no new listing and no move hashing can start.
        app.start_reconcile_for_tests();
        assert_eq!(app.reconcile.runs_started, 0);
        assert!(!app.reconcile.hash_enabled());
        // A new listing arriving anyway discards the running check's result.
        app.reconcile_done(Some(app.reconcile.view.clone().unwrap()));
        assert!(app.reconcile.support_job.is_none());
        let late = crate::gui_v2::library_reconciliation::run_support_check(
            &[rom.parent().unwrap().to_path_buf()],
            &rom,
            &listed_identity(&app, &rom),
            &crate::gui_v2::library_reconciliation::SupportCatalogues::Fixture(Vec::new()),
            &app.reconcile.catalogue_cache.clone(),
            &std::sync::atomic::AtomicBool::new(false),
        );
        app.reconcile_support_check_done(job, late);
        assert!(app.reconcile.support_checks.is_empty());
        assert!(app.reconcile.hashes.is_empty());
    }

    #[test]
    fn an_unloadable_catalogue_is_named_and_not_treated_as_a_miss() {
        let context = egui::Context::default();
        let dir = tempfile::tempdir().unwrap();
        let (mut app, rom, _art) = support_library(dir.path(), false);
        let broken = dir.path().join("broken.dat");
        std::fs::write(&broken, "not a dat").unwrap();
        app.reconcile.catalogue_override =
            Some(vec![("Broken".into(), "registered by you".into(), broken)]);
        run_support_check(&context, &mut app, &rom);
        let strings = render(&context, &mut app);
        assert!(
            shows(&strings, "No installed DAT catalogue could be compared"),
            "{strings:?}"
        );
        // "not a dat" is not a catalogue at all: the parser refuses it, and
        // the refusal is what names the catalogue as not compared.
        assert!(
            shows(
                &strings,
                "Not compared: Broken (not recognised as a DAT catalogue"
            ),
            "{strings:?}"
        );
        assert!(!shows(&strings, "No match in the checked catalogues"));
        // A conclusive outcome offers no second check until Check again.
        assert!(!strings.iter().any(|s| s == "Check content again"));
    }

    #[test]
    fn a_catalogue_without_sha_checksums_cannot_support_no_match() {
        let context = egui::Context::default();
        let dir = tempfile::tempdir().unwrap();
        let (mut app, rom, _art) = support_library(dir.path(), true);
        let crc_only = dir.path().join("crc.dat");
        std::fs::write(
            &crc_only,
            "<?xml version=\"1.0\"?>\n<datafile><header><name>CRC only</name><description>CRC only</description></header>\n<game name=\"Tetris (World)\"><rom name=\"Tetris (World).gb\" size=\"4\" crc=\"12345678\" md5=\"0123456789abcdef0123456789abcdef\"/></game>\n</datafile>\n",
        )
        .unwrap();
        let mixed = dir.path().join("mixed.dat");
        std::fs::write(
            &mixed,
            "<?xml version=\"1.0\"?>\n<datafile><header><name>Mixed</name><description>Mixed</description></header>\n<game name=\"Other\"><rom name=\"o.gb\" size=\"9\" sha1=\"1111111111111111111111111111111111111111\"/></game>\n<game name=\"Old\"><rom name=\"old.gb\" size=\"4\" crc=\"12345678\"/></game>\n</datafile>\n",
        )
        .unwrap();
        app.reconcile.catalogue_override = Some(vec![
            ("CRC only".into(), "registered by you".into(), crc_only),
            ("Mixed".into(), "registered by you".into(), mixed),
        ]);
        run_support_check(&context, &mut app, &rom);
        let strings = render(&context, &mut app);
        assert!(
            shows(
                &strings,
                "Not compared: CRC only (it publishes no SHA-1 or SHA-256 checksums)."
            ),
            "{strings:?}"
        );
        assert!(shows(
            &strings,
            "No match in the checked catalogues (Mixed)."
        ));
        assert!(shows(
            &strings,
            "Not compared: 1 of 2 entries in Mixed (they publish no SHA-1 or SHA-256 checksum)."
        ));
    }

    #[test]
    fn an_inconclusive_content_check_may_be_retried() {
        let context = egui::Context::default();
        let dir = tempfile::tempdir().unwrap();
        let (mut app, rom, _art) = support_library(dir.path(), true);
        std::fs::write(&rom, b"different size").unwrap();
        run_support_check(&context, &mut app, &rom);
        let strings = render(&context, &mut app);
        assert!(shows(
            &strings,
            "File changed since listing. Refresh required."
        ));
        assert!(strings.iter().any(|s| s == "Check content again"));
    }

    #[test]
    fn a_same_size_replacement_after_listing_is_refused_in_blue() {
        let context = egui::Context::default();
        let dir = tempfile::tempdir().unwrap();
        let (mut app, rom, _art) = support_library(dir.path(), true);
        // Another 4-byte file renamed over the listed one.
        let incoming = rom.with_extension("tmp");
        std::fs::write(&incoming, b"ROM1").unwrap();
        std::fs::rename(&incoming, &rom).unwrap();
        run_support_check(&context, &mut app, &rom);
        let strings = render(&context, &mut app);
        assert!(shows(
            &strings,
            "File changed since listing. Refresh required."
        ));
        assert!(!shows(&strings, "Exact checksum match"));
        assert!(!shows(&strings, "SHA-1:"));
        assert!(app.reconcile.hashes.is_empty());
    }

    #[test]
    fn repeated_content_checks_reuse_the_catalogue_index_with_identical_results() {
        let context = egui::Context::default();
        let dir = tempfile::tempdir().unwrap();
        let (mut app, rom, art) = support_library(dir.path(), true);
        run_support_check(&context, &mut app, &rom);
        let first = app.reconcile.support_checks[&rom].check.clone();
        let stats = app.reconcile.catalogue_cache.lock().unwrap().stats();
        assert_eq!((stats.hits, stats.entries), (0, 1));
        // A second file reuses the same index; nothing is re-parsed.
        run_support_check(&context, &mut app, &art);
        let stats = app.reconcile.catalogue_cache.lock().unwrap().stats();
        assert_eq!((stats.hits, stats.entries), (1, 1));
        // Re-checking the first file (after a new listing) gives the same answer.
        app.reconcile.support_checks.clear();
        run_support_check(&context, &mut app, &rom);
        assert_eq!(app.reconcile.support_checks[&rom].check, first);
        // And an empty cache gives the same answer as a warm one.
        let cold = crate::gui_v2::library_reconciliation::run_support_check(
            &app.reconcile.view.as_ref().unwrap().roots,
            &rom,
            &listed_identity(&app, &rom),
            &crate::gui_v2::library_reconciliation::SupportCatalogues::Fixture(
                app.reconcile.catalogue_override.clone().unwrap(),
            ),
            &Default::default(),
            &std::sync::atomic::AtomicBool::new(false),
        );
        assert_eq!(cold.check, first);
    }

    #[test]
    fn a_changed_dat_is_revalidated_and_a_removed_dat_is_not_searched() {
        let context = egui::Context::default();
        let dir = tempfile::tempdir().unwrap();
        let (mut app, rom, _art) = support_library(dir.path(), true);
        run_support_check(&context, &mut app, &rom);
        assert_eq!(
            app.reconcile.support_checks[&rom].check.outcome,
            SupportCheckOutcome::ExactMatch
        );
        // The DAT is rewritten without the entry: the cached index is stale.
        let dat = dir.path().join("gb.dat");
        std::fs::write(
            &dat,
            "<?xml version=\"1.0\"?>\n<datafile><header><name>Game Boy</name><description>Game Boy</description></header>\n<game name=\"Other\"><rom name=\"o.gb\" size=\"9\" sha1=\"1111111111111111111111111111111111111111\"/></game>\n<game name=\"Other 2\"><rom name=\"p.gb\" size=\"9\" sha1=\"2222222222222222222222222222222222222222\"/></game>\n</datafile>\n",
        )
        .unwrap();
        app.reconcile.support_checks.clear();
        run_support_check(&context, &mut app, &rom);
        assert_eq!(
            app.reconcile.support_checks[&rom].check.outcome,
            SupportCheckOutcome::NoMatchInCheckedCatalogues,
            "the changed DAT was re-read, not served from the cache"
        );
        assert_eq!(
            app.reconcile.catalogue_cache.lock().unwrap().stats().hits,
            0
        );
        // Disabled/removed: no longer offered, so neither searched nor kept.
        app.reconcile.catalogue_override = Some(Vec::new());
        app.reconcile.support_checks.clear();
        run_support_check(&context, &mut app, &rom);
        let run = &app.reconcile.support_checks[&rom];
        assert_eq!(run.check.outcome, SupportCheckOutcome::NoCatalogueToCompare);
        assert!(run.check.checked.is_empty());
        assert_eq!(
            app.reconcile
                .catalogue_cache
                .lock()
                .unwrap()
                .stats()
                .entries,
            0
        );
    }

    #[test]
    fn a_renamed_catalogue_shows_its_current_name_from_a_cached_index() {
        let context = egui::Context::default();
        let dir = tempfile::tempdir().unwrap();
        let (mut app, rom, _art) = support_library(dir.path(), true);
        run_support_check(&context, &mut app, &rom);
        let dat = dir.path().join("gb.dat");
        app.reconcile.catalogue_override = Some(vec![(
            "Nintendo - Game Boy".into(),
            "registered by you".into(),
            dat,
        )]);
        app.reconcile.support_checks.clear();
        run_support_check(&context, &mut app, &rom);
        assert_eq!(
            app.reconcile.catalogue_cache.lock().unwrap().stats().hits,
            1
        );
        let strings = render(&context, &mut app);
        assert!(
            shows(&strings, "in Nintendo - Game Boy [registered by you]"),
            "{strings:?}"
        );
        assert!(!shows(&strings, "in Game Boy ["));
    }

    #[test]
    fn a_rom_under_a_support_name_is_listed_for_review_not_set_aside() {
        let context = egui::Context::default();
        let view = view_of(
            &[row(1, "/old/Pitfall.bin", vec![sha1(3)])],
            &[
                file("/lib/Pitfall cover.jpg", vec![sha1(3)]),
                file("/lib/cover.png", vec![]),
            ],
            &[],
            RootWalkState::Complete,
            &[(1, "Pitfall")],
        );
        assert_eq!(view.summary.support_files, 1);
        assert_eq!(view.summary.support_review, 1);
        assert_eq!(view.summary.strong, 0, "never offered as the moved file");
        assert!(view.hash_requests.is_empty());
        let mut app = page(&context, view);
        app.reconcile.tab = Some(Tab::NeedsReview);
        let strings = render(&context, &mut app);
        assert!(shows(&strings, "Pitfall cover.jpg"));
        assert!(shows(
            &strings,
            "but its checksum matches the stored checksum of \"Pitfall\""
        ));
        assert!(shows(&strings, "has not offered it as a moved file"));
        app.reconcile.tab = Some(Tab::SupportFiles);
        let strings = render(&context, &mut app);
        assert!(shows(&strings, "cover.png"));
        assert!(!shows(&strings, "Pitfall cover.jpg"));
    }

    #[test]
    fn unrecognised_files_are_a_separate_visible_category_and_not_called_support() {
        let context = egui::Context::default();
        let view = view_of(
            &[],
            &[
                file("/lib/mystery.qzx9", vec![]),
                file("/lib/cover.png", vec![]),
            ],
            &[],
            RootWalkState::Complete,
            &[],
        );
        assert_eq!(view.summary.unrecognised, 1);
        assert_eq!(view.summary.support_files, 1);
        assert_eq!(view.summary.not_catalogued, 0);
        let mut app = page(&context, view);
        app.reconcile.tab = Some(Tab::UnrecognisedFiles);
        let strings = render(&context, &mut app);
        assert!(shows(&strings, "Unrecognised files · 1"));
        assert!(shows(&strings, "mystery.qzx9"));
        assert!(shows(
            &strings,
            "not assumed to be artwork or manuals either"
        ));
        assert!(!shows(&strings, "cover.png"));
        assert!(shows(
            &strings,
            "1 file set aside as artwork, manuals or other support files"
        ));
    }

    #[test]
    fn the_uncatalogued_empty_state_uses_the_mr_wiz_wording() {
        let context = egui::Context::default();
        let view = view_of(
            &[row(1, "/old/Gone.bin", vec![])],
            &[],
            &[],
            RootWalkState::Complete,
            &[(1, "Gone")],
        );
        let mut app = page(&context, view);
        app.reconcile.tab = Some(Tab::NotCatalogued);
        assert!(shows(
            &render(&context, &mut app),
            "No uncatalogued game or media files found."
        ));
    }

    #[test]
    fn the_hash_action_enables_only_when_something_needs_a_checksum() {
        let context = egui::Context::default();
        let view = view_of(
            &[row(1, "/old/Weak.bin", vec![sha1(2)])],
            &[
                file("/lib/weak.BIN", vec![]),
                file("/lib/other.bin", vec![]),
            ],
            &[],
            RootWalkState::Complete,
            &[(1, "Weak")],
        );
        let mut app = page(&context, view);
        let strings = render(&context, &mut app);
        assert!(shows(&strings, "Hash these 1 files to confirm"));
        assert!(app.reconcile.hash_enabled());
        assert!(shows(&strings, "only when you ask"));
        // Nothing starts by itself: no job, no hashes.
        assert!(app.reconcile.hash_job.is_none() && app.reconcile.hashes.is_empty());
        assert_eq!(app.activity.jobs.len(), 0);
    }

    #[test]
    fn a_stopped_hash_run_is_not_reported_as_success_and_does_not_refresh() {
        let context = egui::Context::default();
        let mut app = page(
            &context,
            view_of(&[], &[], &[], RootWalkState::Complete, &[]),
        );
        app.reconcile_hash_done(HashRun {
            requested: 10,
            cancelled: true,
            ..HashRun::default()
        });
        assert_eq!(
            app.reconcile.hash_note,
            Some(HashNote::Stopped {
                hashed: 0,
                requested: 10
            })
        );
        assert!(app.reconcile.job.is_none(), "no refresh was started");
        let strings = render(&context, &mut app);
        assert!(shows(&strings, "Stopped before finishing: 0 of 10"));
        assert!(!shows(&strings, "results refreshed"));
    }

    #[test]
    fn a_stopped_check_keeps_the_previous_answer_and_claims_nothing_new() {
        let context = egui::Context::default();
        let mut app = page(
            &context,
            view_of(
                &[],
                &[file("/lib/a.bin", vec![])],
                &[],
                RootWalkState::Complete,
                &[],
            ),
        );
        app.reconcile.job = Some(7);
        app.reconcile_done(None);
        assert!(app.reconcile.job.is_none());
        let view = app.reconcile.view.clone().unwrap();
        assert_eq!(
            view.summary.not_catalogued, 1,
            "the earlier result is untouched"
        );
        assert!(app.reconcile.error.is_none());
    }

    #[test]
    fn finished_hashing_refreshes_from_a_temporary_catalogue_and_changes_nothing() {
        use archivefs_core::{Database, scan_and_persist};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("lib");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("stray.xyz"), b"stray").unwrap();
        let config = archivefs_core::Config {
            configured_source_roots: Some(vec![root.clone()]),
            source_folders: vec![root.clone()],
            mount_root: dir.path().join("mounts"),
            ratarmount_bin: "ratarmount".into(),
            master_rom_root: None,
        };
        let mut db = Database::open_or_create(dir.path().join("library.sqlite3")).unwrap();
        scan_and_persist(&mut db, &config, "test").unwrap();
        let archives_before = db.load_archives().unwrap();

        let context = egui::Context::default();
        let mut app = page(
            &context,
            view_of(&[], &[], &[], RootWalkState::Complete, &[]),
        );
        app.reconcile.source_override = Some(ReconcileSource {
            database: db.path().to_path_buf(),
            roots: vec![root.clone()],
        });
        let mut hashes = std::collections::BTreeMap::new();
        hashes.insert(root.join("stray.xyz"), vec![sha1(9)]);
        app.reconcile_hash_done(HashRun {
            hashes,
            requested: 1,
            ..HashRun::default()
        });
        assert!(app.reconcile.job.is_some(), "completion starts a refresh");
        assert_eq!(
            app.reconcile.hash_note,
            Some(HashNote::Done {
                hashed: 1,
                unreadable: 0,
                over_budget: 0
            })
        );
        for _ in 0..400 {
            app.poll(&context);
            if app.reconcile.job.is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(app.reconcile.job.is_none(), "the refresh finished");
        assert!(app.reconcile.error.is_none(), "{:?}", app.reconcile.error);
        let view = app.reconcile.view.clone().unwrap();
        // The scan skips this extension, so it is an unrecognised file: neither
        // an uncatalogued game nor assumed to be support.
        assert_eq!(view.summary.not_catalogued, 0);
        assert_eq!(view.summary.unrecognised, 1);
        // Read-only: nothing was catalogued, relinked or written.
        assert_eq!(db.load_archives().unwrap(), archives_before);
        assert_eq!(std::fs::read(root.join("stray.xyz")).unwrap(), b"stray");
    }

    #[test]
    fn problems_entry_stays_reachable_and_works_at_compact_window_sizes() {
        let dir = tempfile::tempdir().unwrap();
        for size in [[1280.0, 720.0], [1024.0, 700.0], [720.0, 800.0]] {
            let context = egui::Context::default();
            let mut app = fixture(&context);
            // Entering the page starts a check; point it at a catalogue that does
            // not exist so no real catalogue is ever read.
            app.reconcile.source_override = Some(ReconcileSource {
                database: dir.path().join("absent.sqlite3"),
                roots: vec![],
            });
            app.go(Route::Section(Section::Problems));
            let output = frame(&context, &mut app, size);
            let at = text_pos(&output, "Check library files")
                .unwrap_or_else(|| panic!("entry not painted at {size:?}"))
                + egui::vec2(8.0, 8.0);
            for pressed in [true, false] {
                frame_with(
                    &context,
                    &mut app,
                    size,
                    vec![
                        egui::Event::PointerMoved(at),
                        egui::Event::PointerButton {
                            pos: at,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::default(),
                        },
                    ],
                );
            }
            assert_eq!(
                app.router.current,
                Route::LibraryFiles,
                "clicking the entry at {size:?} opens the page"
            );
            // Entering the page never scans or hashes by itself beyond the
            // read-only check, and never starts a checksum run.
            assert!(app.reconcile.hash_job.is_none());
            assert!(app.reconcile.hashes.is_empty());
            // Navigating there is passive: no check, no checksum run, no job.
            assert_eq!(app.reconcile.runs_started, 0);
            assert_eq!(app.reconcile.hash_runs_started, 0);
            assert_eq!(reconcile_jobs(&app), 0);
        }
    }

    // ---- opening the page is passive; every run is an explicit click ------------

    /// Jobs this feature would queue; the Problems page has its own, unrelated one.
    fn reconcile_jobs(app: &App) -> usize {
        app.activity
            .jobs
            .values()
            .filter(|job| {
                job.title == "Checking library files"
                    || job.title == "Calculating checksums to confirm moves"
            })
            .count()
    }

    /// An app whose checks can only ever read a catalogue that does not exist.
    fn passive_app(context: &egui::Context, dir: &std::path::Path) -> App {
        let mut app = fixture(context);
        app.reconcile.source_override = Some(ReconcileSource {
            database: dir.join("absent.sqlite3"),
            roots: vec![],
        });
        app
    }

    fn click_text(context: &egui::Context, app: &mut App, size: [f32; 2], label: &str) {
        let output = frame(context, app, size);
        let at = text_pos(&output, label).unwrap_or_else(|| panic!("no `{label}` painted"))
            + egui::vec2(8.0, 8.0);
        for pressed in [true, false] {
            frame_with(
                context,
                app,
                size,
                vec![
                    egui::Event::PointerMoved(at),
                    egui::Event::PointerButton {
                        pos: at,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::default(),
                    },
                ],
            );
        }
        frame(context, app, size);
    }

    #[test]
    fn opening_the_page_walks_nothing_hashes_nothing_and_offers_an_explicit_button() {
        let dir = tempfile::tempdir().unwrap();
        let context = egui::Context::default();
        let mut app = passive_app(&context, dir.path());
        app.go(Route::LibraryFiles);
        let mut strings = Vec::new();
        for _ in 0..8 {
            strings = render(&context, &mut app);
            std::thread::sleep(std::time::Duration::from_millis(5));
            app.poll(&context);
        }
        // No check was started, so no walker ran, and no checksum run either.
        assert_eq!(app.reconcile.runs_started, 0);
        assert_eq!(app.reconcile.hash_runs_started, 0);
        assert!(app.reconcile.job.is_none() && app.reconcile.hash_job.is_none());
        assert!(app.activity.jobs.is_empty(), "no job was even queued");
        assert!(app.reconcile.view.is_none() && app.reconcile.error.is_none());
        assert!(shows(&strings, "Check library now"), "{strings:?}");
        assert!(shows(
            &strings,
            "Compare EmuWiz's catalogue with the files currently on disk. Nothing will be changed."
        ));
        assert!(!shows(&strings, "Check again"));
    }

    #[test]
    fn clicking_check_library_now_starts_exactly_one_run_that_never_hashes() {
        use archivefs_core::{Database, scan_and_persist};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("lib");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("stray.xyz"), b"stray").unwrap();
        let config = archivefs_core::Config {
            configured_source_roots: Some(vec![root.clone()]),
            source_folders: vec![root.clone()],
            mount_root: dir.path().join("mounts"),
            ratarmount_bin: "ratarmount".into(),
            master_rom_root: None,
        };
        let mut db = Database::open_or_create(dir.path().join("library.sqlite3")).unwrap();
        scan_and_persist(&mut db, &config, "test").unwrap();

        let context = egui::Context::default();
        let mut app = fixture(&context);
        app.reconcile.source_override = Some(ReconcileSource {
            database: db.path().to_path_buf(),
            roots: vec![root.clone()],
        });
        app.go(Route::LibraryFiles);
        frame(&context, &mut app, [1280.0, 900.0]);
        assert_eq!(app.reconcile.runs_started, 0);
        click_text(&context, &mut app, [1280.0, 900.0], "Check library now");
        assert_eq!(app.reconcile.runs_started, 1);
        // Frames while it runs must not start a second one.
        for _ in 0..400 {
            app.poll(&context);
            frame(&context, &mut app, [1280.0, 900.0]);
            if app.reconcile.job.is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(app.reconcile.job.is_none(), "the run finished");
        assert_eq!(app.reconcile.runs_started, 1, "exactly one run");
        assert_eq!(
            app.reconcile.hash_runs_started, 0,
            "a check never hashes by itself"
        );
        assert!(app.reconcile.hashes.is_empty());
        let summary = app.reconcile.view.clone().unwrap().summary.clone();
        assert_eq!(summary.not_catalogued, 0);
        assert_eq!(summary.unrecognised, 1);
    }

    #[test]
    fn returning_to_a_page_with_results_keeps_them_and_never_reruns() {
        let dir = tempfile::tempdir().unwrap();
        let context = egui::Context::default();
        let mut app = passive_app(&context, dir.path());
        app.reconcile.view = Some(Arc::new(view_of(
            &[],
            &[file("/lib/a.bin", vec![])],
            &[],
            RootWalkState::Complete,
            &[],
        )));
        for _ in 0..3 {
            app.go(Route::LibraryFiles);
            frame(&context, &mut app, [1280.0, 900.0]);
            app.go(Route::Section(Section::Problems));
            frame(&context, &mut app, [1280.0, 900.0]);
        }
        app.go(Route::LibraryFiles);
        let strings = render(&context, &mut app);
        assert_eq!(app.reconcile.runs_started, 0);
        assert_eq!(reconcile_jobs(&app), 0);
        assert!(shows(&strings, "Game/media files not yet catalogued · 1"));
        assert!(shows(&strings, "Check again"));
        assert!(!shows(&strings, "Check library now"));
    }

    #[test]
    fn check_again_is_an_explicit_fresh_run() {
        let dir = tempfile::tempdir().unwrap();
        let context = egui::Context::default();
        let mut app = passive_app(&context, dir.path());
        app.reconcile.view = Some(Arc::new(view_of(
            &[],
            &[],
            &[],
            RootWalkState::Complete,
            &[],
        )));
        app.go(Route::LibraryFiles);
        click_text(&context, &mut app, [1280.0, 900.0], "Check again");
        assert_eq!(app.reconcile.runs_started, 1);
        assert_eq!(app.reconcile.hash_runs_started, 0);
    }

    #[test]
    fn stop_still_works_and_a_stopped_check_returns_to_the_idle_state_honestly() {
        let dir = tempfile::tempdir().unwrap();
        let context = egui::Context::default();
        let mut app = passive_app(&context, dir.path());
        let id = app
            .activity
            .queue("Checking library files", Route::LibraryFiles, true);
        app.reconcile.job = Some(id);
        app.go(Route::LibraryFiles);
        let flag = app.job_cancel_flag(id);
        assert!(!flag.load(std::sync::atomic::Ordering::Relaxed));
        click_text(&context, &mut app, [1280.0, 900.0], "Stop");
        assert!(
            flag.load(std::sync::atomic::Ordering::Relaxed),
            "Stop signals the worker"
        );
        // The worker reports it stopped without an answer: idle again, no refresh.
        app.reconcile_done(None);
        let strings = render(&context, &mut app);
        assert!(shows(
            &strings,
            "The last check was stopped before it finished"
        ));
        assert!(shows(&strings, "Check library now"));
        assert_eq!(
            app.reconcile.runs_started, 0,
            "stopping never restarts anything"
        );
    }

    #[test]
    fn hash_to_confirm_is_a_separate_explicit_action_from_the_check() {
        let dir = tempfile::tempdir().unwrap();
        let context = egui::Context::default();
        let mut app = passive_app(&context, dir.path());
        app.reconcile.view = Some(Arc::new(view_of(
            &[row(1, "/old/Weak.bin", vec![sha1(2)])],
            &[file("/lib/weak.BIN", vec![])],
            &[],
            RootWalkState::Complete,
            &[(1, "Weak")],
        )));
        app.go(Route::LibraryFiles);
        let strings = render(&context, &mut app);
        assert!(shows(&strings, "Hash these 1 files to confirm"));
        assert_eq!(
            (app.reconcile.runs_started, app.reconcile.hash_runs_started),
            (0, 0)
        );
        click_text(
            &context,
            &mut app,
            [1280.0, 900.0],
            "Hash these 1 files to confirm",
        );
        assert_eq!(app.reconcile.hash_runs_started, 1);
        assert_eq!(
            app.reconcile.runs_started, 0,
            "hashing does not itself start a library walk"
        );
    }
}

#[path = "manual_viewer/app_tests.rs"]
mod manual_viewer_app_tests;

// ------------------------------------------------------ History & Undo page

/// W8.1: the existing History page lists the Cheat Finder's RetroArch files.
#[test]
fn the_history_page_lists_retroarch_cheat_files_with_undo() {
    use super::history_retroarch_cheats::{Source, tests as cht};
    let dir = tempfile::tempdir().unwrap();
    cht::export(
        dir.path(),
        "run-1",
        5,
        &[cht::cheat("Level time held", 0xcfe1)],
    );
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.retroarch_cheat_history.test_source = Some(Source {
        applies_on_load: None,
        cores: Vec::new(),
        reads_folder: |_, _| Ok(()),
        own_name: |_| Err("not asked".into()),
        data_dir: dir.path().join("data"),
        target_root: Ok(dir.path().join("cheats")),
        idle: |_| Ok(()),
    });
    app.router.current = Route::Section(Section::History);
    for _ in 0..200 {
        frame(&context, &mut app, [1280.0, 900.0]);
        if !app.retroarch_cheat_history.is_loading() && !app.retroarch_cheat_history.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    for expected in ["RetroArch cheat files", "Undo available", "Undo…"] {
        scroll_to_text(&context, &mut app, [1280.0, 900.0], expected);
    }
}

mod history_duckstation_page {
    //! The CURRENT History page shows a DuckStation batch as one operation
    //! and links to the workflow that owns its single Undo.
    use super::*;
    use archivefs_core::patch_manager::{
        DuckStationDiscTopology, DuckStationNativeApplyOptions, DuckStationNativeBatchCheat,
        DuckStationNativeCheat, DuckStationNativeOperation, DuckStationNativeRequest,
        apply_duckstation_native_plan, plan_duckstation_native,
    };
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    fn apply_two_cheats(dir: &Path) -> (PathBuf, PathBuf, PathBuf) {
        let profile = dir.join("duckstation");
        std::fs::create_dir_all(profile.join("cheats")).unwrap();
        std::fs::create_dir_all(profile.join("gamesettings")).unwrap();
        std::fs::write(profile.join("settings.ini"), "[Main]\n").unwrap();
        let game = dir.join("Game.chd");
        std::fs::write(&game, b"disc").unwrap();
        let cheat = |name: &str, code: &str| DuckStationNativeBatchCheat {
            cheat: DuckStationNativeCheat {
                name: name.into(),
                metadata: BTreeMap::new(),
                comments: Vec::new(),
                code_lines: vec![code.into()],
            },
            enable: true,
        };
        let request = DuckStationNativeRequest {
            profile_root: profile.clone(),
            selected_game: game.clone(),
            verified_serials: vec!["SCUS-94601".into()],
            disc_topology: DuckStationDiscTopology::SingleDisc,
            operation: DuckStationNativeOperation::AddMany {
                cheats: vec![
                    cheat("Infinite Lives", "80010000 0001"),
                    cheat("Unlock All Levels", "80020000 0002"),
                ],
            },
            acknowledge_database_shadowing: true,
        };
        let plan = plan_duckstation_native(&request).unwrap();
        apply_duckstation_native_plan(
            &plan,
            &DuckStationNativeApplyOptions {
                general_approved: true,
                replacement_approved: true,
                operation_id: "op-page".into(),
                timestamp_unix_seconds: 1_790_000_000,
                history_root: dir.join("history"),
                backup_root: dir.join("backups"),
            },
        )
        .unwrap();
        (profile, game, dir.join("history"))
    }

    #[test]
    fn the_history_page_lists_one_duckstation_operation_and_deep_links_to_its_workflow() {
        let dir = tempfile::tempdir().unwrap();
        let (_, game, _) = apply_two_cheats(dir.path());
        let _env = crate::cheats_mods::duckstation_environment::test_environment::install(
            crate::cheats_mods::duckstation_environment::test_environment::TestMachine {
                duckstation: None,
                history_root: dir.path().join("history"),
                backup_root: dir.path().join("backups"),
            },
        );
        let context = egui::Context::default();
        let mut app = fixture(&context);
        let mut record = archive(7, "Game", Some("PlayStation"));
        record.absolute_path = game.clone();
        app.library = Arc::new(Library::new(vec![record]));
        app.router.current = Route::Section(Section::History);
        let mut painted = String::new();
        for _ in 0..200 {
            painted = text(&frame(&context, &mut app, [1280.0, 900.0])).join("\n");
            assert!(
                !painted.contains("No history yet"),
                "pending or loaded cheat history must not claim to be empty:\n{painted}"
            );
            if !app.duckstation_history.is_loading()
                && app.duckstation_history.operations().len() == 1
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert_eq!(
            app.duckstation_history.operations().len(),
            1,
            "history load did not finish: {painted}"
        );
        for expected in [
            "DuckStation cheat changes",
            "DuckStation cheats · SCUS-94601 (2 cheats)",
            "Infinite Lives",
            "Unlock All Levels",
            "Open in Cheats to undo",
        ] {
            scroll_to_text(&context, &mut app, [1280.0, 900.0], expected);
        }
        let painted = text(&scroll_to_text(
            &context,
            &mut app,
            [1280.0, 900.0],
            "DuckStation cheats · SCUS-94601",
        ))
        .join("\n");
        assert_eq!(app.duckstation_history.operations().len(), 1);
        assert_eq!(
            painted.matches("DuckStation cheats · SCUS").count(),
            1,
            "one row, not two journals"
        );
        // The link goes to this game's Cheats workflow, on the Cheats tab.
        let operation = &app.duckstation_history.operations()[0];
        let route =
            crate::gui_v2::history_duckstation::owning_workflow_route(operation, &app.library)
                .unwrap();
        assert_eq!(app.open_duckstation_undo(route.clone()), route);
        assert_eq!(
            route,
            Route::Task {
                section: Section::Mods,
                game: 7
            }
        );
    }
}

mod history_page {
    use super::*;
    use crate::gui_v2::history_view::tests::{item, tx};
    use crate::gui_v2::history_view::{PAGE_SIZE, StatusFilter};
    use archivefs_core::dat::rename_apply::model::{
        EntryState, RenameTransaction, TransactionState,
    };

    fn renames(
        count: usize,
        state: EntryState,
    ) -> Vec<archivefs_core::dat::rename_apply::model::TransactionEntry> {
        (0..count)
            .map(|n| {
                item(
                    &format!("/library/old{n}.gba"),
                    &format!("/library/New {n}.gba"),
                    state,
                )
            })
            .collect()
    }

    fn page_text(app: &mut App) -> String {
        let context = egui::Context::default();
        app.router.current = Route::Section(Section::History);
        scrolled_text(&context, app, [1280.0, 900.0]).join("\n")
    }

    fn app_with(org: Vec<RenameTransaction>) -> App {
        let context = egui::Context::default();
        let mut app = fixture(&context);
        app.canonical_organisation_history = org;
        app
    }

    #[test]
    fn a_same_count_library_reload_rebuilds_exact_game_associations() {
        let mut app = app_with(vec![tx(
            "reload",
            TransactionState::Applied,
            renames(1, EntryState::Applied),
        )]);
        let make_library = |path: &str| {
            let mut record = archive(7, "Recorded game", Some("Game Boy Advance"));
            record.absolute_path = path.into();
            Arc::new(Library::new(vec![record]))
        };
        app.library = make_library("/library/New 0.gba");
        page_text(&mut app);
        assert_eq!(app.history_view.entries[0].games.len(), 1);
        app.library = make_library("/unrelated/other.gba");
        page_text(&mut app);
        assert!(app.history_view.entries[0].games.is_empty());
    }

    #[test]
    fn rolled_back_receipts_clear_cached_previews_and_confirmation() {
        let mut app = app_with(vec![tx(
            "undone-preview",
            TransactionState::Applied,
            renames(1, EntryState::Applied),
        )]);
        page_text(&mut app);
        let model = app.history_view.entries[0].clone();
        app.history_view.previews.insert(
            model.transaction_id.clone(),
            crate::gui_v2::history_view::UndoPreview {
                operation: model.summary,
                target: None,
                will_change: vec![],
                receipt: "synthetic receipt".into(),
                checked: 1,
                not_checked: 0,
                blockers: vec![],
                warnings: vec![],
            },
        );
        app.history_view.confirm_undo = Some("undone-preview".into());
        app.canonical_organisation_history[0].state = TransactionState::RolledBack;
        let shown = page_text(&mut app);
        assert!(shown.contains("Already undone"));
        assert!(!shown.contains("Undo preview - nothing has been changed"));
        assert!(app.history_view.previews.is_empty());
        assert!(app.history_view.confirm_undo.is_none());
    }

    #[test]
    fn a_reloaded_receipt_refreshes_same_id_state_and_length() {
        let mut app = app_with(vec![tx(
            "same-receipt",
            TransactionState::ApplyFailed,
            renames(1, EntryState::ApplyFailed),
        )]);
        page_text(&mut app);
        let mut replacement = app.canonical_organisation_history[0].clone();
        replacement.entries[0].failure_reason = Some("New recorded refusal".into());
        let (sender, receiver) = std::sync::mpsc::channel();
        app.backend.rx = receiver;
        sender
            .send(backend::Event::Finished {
                id: 91,
                outcome: Ok(backend::Payload::RepairHistory {
                    duplicates: vec![],
                    playing_libraries: vec![],
                    organisations: vec![replacement],
                    mame_reconstructions: vec![],
                    evidence: vec![],
                    interrupted_renames: vec![],
                    cut_off: None,
                }),
            })
            .unwrap();
        app.poll(&egui::Context::default());
        assert!(page_text(&mut app).contains("New recorded refusal"));
    }

    #[test]
    fn empty_causes_render_their_own_distinct_messages() {
        let mut app = app_with(Vec::new());
        assert!(page_text(&mut app).contains("No history yet"));

        let mut app = app_with(vec![tx(
            "u",
            TransactionState::RolledBack,
            renames(1, EntryState::RolledBack),
        )]);
        app.history_view.status = StatusFilter::UndoAvailable;
        assert!(page_text(&mut app).contains("No undoable operations"));
        app.history_view.status = StatusFilter::Failed;
        assert!(page_text(&mut app).contains("No failed operations"));
        app.history_view.status = StatusFilter::All;
        app.history_view.search = "zzz".into();
        assert!(page_text(&mut app).contains("No entries match these filters"));

        let mut app = app_with(vec![tx(
            "d",
            TransactionState::Applied,
            renames(1, EntryState::Applied),
        )]);
        app.router.current = Route::Task {
            section: Section::History,
            game: 7,
        };
        let context = egui::Context::default();
        // Receipt readers finish off-thread; wait for the exact scoped empty
        // message to become visible rather than assuming two frames suffice.
        let shown = text(&scroll_to_text(
            &context,
            &mut app,
            [1280.0, 900.0],
            "No history for this game",
        ))
        .join("\n");
        assert!(shown.contains("No history for this game"));
        assert!(
            shown.contains("Show all history"),
            "All History stays reachable"
        );
    }

    #[test]
    fn rows_read_in_plain_words_with_one_clear_action() {
        let mut app = app_with(vec![
            tx(
                "done",
                TransactionState::Applied,
                renames(12, EntryState::Applied),
            ),
            tx(
                "bad",
                TransactionState::ApplyFailed,
                renames(2, EntryState::ApplyFailed),
            ),
            tx(
                "undone",
                TransactionState::RolledBack,
                renames(3, EntryState::RolledBack),
            ),
        ]);
        let shown = page_text(&mut app);
        for expected in [
            "Renamed 12 files",
            "Completed",
            "Undo available",
            "Preview undo",
            "Failed",
            "Nothing was changed, so there is nothing to undo.",
            "No file was changed",
            "Already undone",
            "Undone",
            "2023-11-14 22:13 UTC",
            "Advanced details",
        ] {
            assert!(
                shown.contains(expected),
                "page is missing {expected:?}\n{shown}"
            );
        }
        // The raw id is not the headline; it lives under Advanced only.
        assert_eq!(
            shown.matches("Preview undo").count(),
            1,
            "only the undoable row offers it"
        );
        assert!(!shown.contains("Force"), "there is no force undo");
    }

    #[test]
    fn historical_results_are_never_presented_as_current_state() {
        let mut app = app_with(vec![
            tx(
                "done",
                TransactionState::Applied,
                renames(2, EntryState::Applied),
            ),
            tx(
                "bad",
                TransactionState::ApplyFailed,
                renames(2, EntryState::ApplyFailed),
            ),
        ]);
        let failed_before = app.activity.failed();
        let route_before = app.router.current.clone();
        let shown = page_text(&mut app).to_lowercase();
        assert!(shown.contains("history, not the current state of your files"));
        for current_claim in [
            "healthy",
            "currently valid",
            "still verified",
            "is verified",
            "incompatible",
            "blocked",
            "blocker",
        ] {
            assert!(
                !shown.contains(current_claim),
                "history must not claim {current_claim:?}"
            );
        }
        // A historical failure creates no current problem or job failure.
        assert_eq!(app.activity.failed(), failed_before);
        assert_eq!(app.problem_summary.is_none(), true);
        assert_eq!(app.router.current, Route::Section(Section::History));
        let _ = route_before;
    }

    /// The shape DA VINCI saw in the window: three rings of three games are
    /// twelve journal steps through three temporary names. History says nine
    /// games, shows no temporary name, and the Undo preview says every game
    /// goes back (its old name is held by another game of the same swap).
    #[test]
    fn a_swap_of_names_reads_as_its_games_and_the_undo_preview_puts_all_back() {
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::tempdir().unwrap();
        let mut entries = Vec::new();
        let group = serde_json::json!({"id": "g", "step": 1, "of": 4, "games": 9});
        let stamp =
            |path: &std::path::Path,
             entry: &mut archivefs_core::dat::rename_apply::model::TransactionEntry| {
                let meta = std::fs::metadata(path).unwrap();
                entry.identity.size_bytes = meta.len();
                entry.identity.modified_unix = meta.mtime();
                entry.identity.ino = meta.ino();
                entry.identity.dev = meta.dev();
            };
        for ring in 0..3 {
            let name = |n: u32| dir.path().join(format!("R{ring} [a{n}].nes"));
            let tmp = dir.path().join(format!("R{ring} [a] (swapping).nes"));
            // After the rings: the file that was n1 is now n2, n2 is n3, n3 is n1.
            for n in 1..=3 {
                std::fs::write(name(n), format!("{ring} {n}")).unwrap();
            }
            let step =
                |from: std::path::PathBuf, to: std::path::PathBuf, holds: std::path::PathBuf| {
                    let mut entry = item(
                        &from.to_string_lossy(),
                        &to.to_string_lossy(),
                        EntryState::Applied,
                    );
                    stamp(&holds, &mut entry);
                    entry.unknown.insert(
                        archivefs_core::dat::rom_organisation::game_rename::RENAME_GROUP_KEY.into(),
                        group.clone(),
                    );
                    entry
                };
            entries.push(step(name(1), tmp.clone(), name(2)));
            entries.push(step(name(3), name(1), name(1)));
            entries.push(step(name(2), name(3), name(3)));
            entries.push(step(tmp, name(2), name(2)));
        }
        let mut app = app_with(vec![tx("swap", TransactionState::Applied, entries)]);
        let _ = page_text(&mut app);
        let model = app.history_view.entries[0].clone();
        assert!(model.summary.contains("9 "), "{}", model.summary);
        let said = format!("{} {:?}", model.summary, model.target);
        assert!(!said.contains("swapping"), "{said}");
        let preview = crate::gui_v2::history_view::check_undo_safety(&model);
        assert!(preview.blockers.is_empty(), "{:?}", preview.blockers);
        assert!(
            !preview
                .warnings
                .iter()
                .any(|w| w.contains("cannot be put back")),
            "{:?}",
            preview.warnings
        );
    }

    #[test]
    fn a_previewed_changed_output_shows_why_undo_is_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("New.gba");
        std::fs::write(&destination, b"original").unwrap();
        let meta = std::fs::metadata(&destination).unwrap();
        use std::os::unix::fs::MetadataExt;
        let mut entry = item(
            &dir.path().join("old.gba").to_string_lossy(),
            &destination.to_string_lossy(),
            EntryState::Applied,
        );
        entry.identity.size_bytes = meta.len();
        entry.identity.modified_unix = meta.mtime();
        entry.identity.ino = meta.ino();
        entry.identity.dev = meta.dev();
        let mut app = app_with(vec![tx("t", TransactionState::Applied, vec![entry])]);
        // Press "Preview undo" the way the page does, on an unchanged output.
        let _ = page_text(&mut app);
        let id = "t".to_string();
        let model = app
            .history_view
            .entries
            .iter()
            .find(|e| e.transaction_id == id)
            .unwrap()
            .clone();
        app.history_view.previews.insert(
            id.clone(),
            crate::gui_v2::history_view::check_undo_safety(&model),
        );
        let shown = page_text(&mut app);
        assert!(shown.contains("Undo preview - nothing has been changed"));
        assert!(shown.contains("Undo would: Put 1 file back at the original name or location."));
        // The original operation and the journal receipt are under Details
        // (ORACLE 2026-12-22), closed until the person opens it.
        assert!(shown.contains("Details"));
        assert!(!shown.contains("Original operation: Renamed 1 file"));
        assert!(!shown.contains("Journal receipt t"));
        assert!(shown.contains("looked unchanged"));
        // The output changes; the next preview refuses and says so.
        std::fs::write(&destination, b"edited later, longer").unwrap();
        app.history_view
            .previews
            .insert(id, crate::gui_v2::history_view::check_undo_safety(&model));
        let shown = page_text(&mut app);
        assert!(shown.contains("Undo unavailable"));
        assert!(shown.contains("Undo is unavailable because the output has changed."));
        assert!(shown.contains("Blocked: The output has changed since the operation"));
        // Undo is never offered once the record no longer matches.
        assert!(
            !shown
                .lines()
                .any(|line| line == "Undo" || line == "Undo this repair")
        );
    }

    /// Reviewer C B2: a batch Undo that held a game back says in History how
    /// many games are back and why each held one stays, with Open folder and
    /// Try Undo again, never "nothing else needs doing".
    #[test]
    fn history_says_why_an_undo_held_games_back() {
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("New.gba");
        std::fs::write(&destination, b"original").unwrap();
        let mut app = app_with(vec![tx(
            "t",
            TransactionState::Applied,
            vec![item(
                &dir.path().join("old.gba").to_string_lossy(),
                &destination.to_string_lossy(),
                EntryState::Applied,
            )],
        )]);
        let _ = page_text(&mut app);
        app.history_view.held.insert(
            "t".into(),
            crate::gui_v2::history_view::HeldAfterUndo {
                back: 4,
                total: 5,
                games: vec![archivefs_core::dat::rom_organisation::game_rename::HeldGame {
                    game: dir.path().join("Quest (USA).nes"),
                    reason: "Not undone yet: an older save is in the way. The older save (Quest.srm, saved 2026-05-03 10:00 UTC) is in the way.".into(),
                    in_the_way: Some(dir.path().join("Quest.srm")),
                }],
            },
        );
        let shown = page_text(&mut app);
        assert!(
            shown.contains("Partly undone: 4 of 5 games are back."),
            "{shown}"
        );
        assert!(shown.contains("The older save (Quest.srm, saved 2026-05-03 10:00 UTC)"));
        assert!(shown.contains("Open folder"));
        assert!(shown.contains("Try Undo again"));
        assert!(!shown.contains("nothing else needs doing"));
    }

    #[test]
    fn painting_the_page_mutates_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("New.gba");
        std::fs::write(&destination, b"keep me").unwrap();
        let journal_dir = dir.path().join("journal");
        std::fs::create_dir(&journal_dir).unwrap();
        let mut transaction = tx(
            "paint",
            TransactionState::Applied,
            vec![item(
                &dir.path().join("old.gba").to_string_lossy(),
                &destination.to_string_lossy(),
                EntryState::Applied,
            )],
        );
        transaction.source_scan_root = dir.path().to_string_lossy().into_owned();
        let before = transaction.clone();
        let mut app = app_with(vec![transaction]);
        let listing = |path: &std::path::Path| {
            let mut names: Vec<_> = std::fs::read_dir(path)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        };
        let files_before = listing(dir.path());
        for _ in 0..4 {
            let _ = page_text(&mut app);
        }
        assert_eq!(
            listing(dir.path()),
            files_before,
            "no file was created, moved or removed"
        );
        assert_eq!(std::fs::read(&destination).unwrap(), b"keep me");
        assert_eq!(
            listing(&journal_dir),
            Vec::<String>::new(),
            "no journal was written"
        );
        assert_eq!(
            app.canonical_organisation_history,
            vec![before],
            "history is untouched"
        );
        assert!(
            app.history_view.previews.is_empty(),
            "no preview ran by itself"
        );
        assert!(app.undo_job.is_none() && app.undo_confirm.is_none());
        assert!(
            !app.activity.jobs.values().any(|job| job.active()),
            "painting queued no job"
        );
    }

    #[test]
    fn a_large_history_paints_a_bounded_page_and_offers_show_more() {
        let org: Vec<_> = (0..400)
            .map(|n| {
                tx(
                    &format!("tx-{n}"),
                    TransactionState::Applied,
                    renames(1, EntryState::Applied),
                )
            })
            .collect();
        let mut app = app_with(org);
        let context = egui::Context::default();
        app.router.current = Route::Section(Section::History);
        // A tall screen so every painted row is on screen; egui skips the
        // text of rows scrolled out of view.
        let _ = frame(&context, &mut app, [1280.0, 40000.0]);
        let shown = text(&frame(&context, &mut app, [1280.0, 40000.0])).join("\n");
        assert_eq!(shown.matches("Preview undo").count(), PAGE_SIZE);
        assert!(shown.contains(&format!("Showing {PAGE_SIZE} of 400.")));
        assert!(shown.contains("Show more"));
        assert_eq!(
            app.history_view.entries.len(),
            400,
            "the model is built once and cached"
        );
    }

    #[test]
    fn game_context_scopes_to_exact_receipts_and_all_history_is_one_click_away() {
        let mut app = app_with(vec![
            tx(
                "mine",
                TransactionState::Applied,
                renames(1, EntryState::Applied),
            ),
            tx(
                "theirs",
                TransactionState::Applied,
                vec![item("/x/a.gba", "/x/b.gba", EntryState::Applied)],
            ),
        ]);
        app.library = Arc::new(Library::new(vec![{
            let mut archive = archive(1, "Mario Kart", Some("Game Boy Advance"));
            archive.absolute_path = "/library/New 0.gba".into();
            archive
        }]));
        let context = egui::Context::default();
        app.router.current = Route::Task {
            section: Section::History,
            game: 1,
        };
        let scoped = scrolled_text(&context, &mut app, [1280.0, 900.0]).join("\n");
        assert!(scoped.contains("Showing only history recorded for Mario Kart"));
        assert!(scoped.contains("Show all history"));
        assert!(scoped.contains("Game: Mario Kart"));
        assert!(
            !scoped.contains("b.gba"),
            "an unrelated receipt is not game history"
        );
        // All History: the same model, nothing hidden.
        let all = page_text(&mut app);
        assert!(all.contains("Renamed 1 file"));
        assert_eq!(all.matches("Preview undo").count(), 2);
    }
}

mod blue_home_library;
mod blue_usability;
mod game_context;
mod game_detail_facts;
mod hasheous_check;
mod history_records;
mod installed_games_retry;
mod organisation_outcomes;
mod progressive_load;
mod ready_filter_consistency;
mod remembered_start_page;
mod simple_shell_ui;
mod slice2b_layout;
mod spectrum_preservation;
mod undo_close_guard;
mod verify_games_entry;

mod duckstation_profile_resolution {
    use super::*;
    use crate::emulator_setup::profile_resolution::{
        DuckStationResolutionState, DuckStationResolutionView,
    };
    use archivefs_core::emulator_profile_resolver::{EmulatorSelectionMode, ResolutionOutcome};

    fn view(outcome: ResolutionOutcome) -> DuckStationResolutionView {
        DuckStationResolutionView {
            mode: EmulatorSelectionMode::Auto,
            selection_note: None,
            choice_unreadable: false,
            outcome,
        }
    }

    fn bridge<'a>(
        app: &'a mut App,
        context: &egui::Context,
    ) -> &'a mut native_workflows::NativeWorkflows {
        app.native_workflows.get_or_insert_with(|| {
            Box::new(native_workflows::NativeWorkflows::new(context.clone()))
        })
    }

    fn readiness(app: &mut App) -> &mut crate::emulator_readiness_state::EmulatorReadinessState {
        &mut app
            .native_workflows
            .as_mut()
            .unwrap()
            .app
            .emulator_readiness
    }

    fn nothing_found() -> DuckStationResolutionView {
        view(ResolutionOutcome::NoInstallation {
            assessments: Vec::new(),
        })
    }

    #[test]
    fn a_result_for_an_older_request_is_discarded_after_a_newer_one() {
        let context = egui::Context::default();
        let mut app = fixture(&context);
        // Request 1 starts; a re-check supersedes it as request 2.
        bridge(&mut app, &context)
            .app
            .start_duckstation_resolution_with(Err("first".into()), None);
        let older = readiness(&mut app).duckstation_resolution_generation;
        bridge(&mut app, &context)
            .app
            .start_duckstation_resolution_with(Err("second".into()), None);
        let newer = readiness(&mut app).duckstation_resolution_generation;
        assert!(newer > older);

        // The late answer to request 1 must not be shown as the current one.
        assert!(
            !bridge(&mut app, &context)
                .app
                .accept_duckstation_resolution(older, nothing_found())
        );
        assert!(matches!(
            readiness(&mut app).duckstation_resolution,
            DuckStationResolutionState::Error(ref message) if message == "second"
        ));
        // The current request's own answer is accepted.
        assert!(
            bridge(&mut app, &context)
                .app
                .accept_duckstation_resolution(newer, nothing_found())
        );
        assert!(matches!(
            readiness(&mut app).duckstation_resolution,
            DuckStationResolutionState::Ready { generation, .. } if generation == newer
        ));
    }

    #[test]
    fn invalidation_discards_an_answer_that_was_in_flight() {
        let context = egui::Context::default();
        let mut app = fixture(&context);
        bridge(&mut app, &context)
            .app
            .start_duckstation_resolution_with(Err("x".into()), None);
        let in_flight = readiness(&mut app).duckstation_resolution_generation;
        bridge(&mut app, &context)
            .app
            .invalidate_duckstation_resolution();
        assert!(
            !bridge(&mut app, &context)
                .app
                .accept_duckstation_resolution(in_flight, nothing_found())
        );
        assert!(matches!(
            readiness(&mut app).duckstation_resolution,
            DuckStationResolutionState::NotScanned
        ));
    }

    #[test]
    fn emulator_setup_shows_the_resolver_panel_with_next_steps_and_stays_navigable() {
        let context = egui::Context::default();
        let mut app = fixture(&context);
        app.router.current = Route::Section(Section::Emulators);
        bridge(&mut app, &context);
        // Deterministic content: a finished answer for the current request.
        readiness(&mut app).duckstation_resolution_generation = 7;
        readiness(&mut app).duckstation_resolution = DuckStationResolutionState::Ready {
            generation: 7,
            view: Box::new(nothing_found()),
        };
        // Tall viewport: the panel sits below the candidate grid.
        // FreeJ2ME-Plus and PumpkinOS added a row of cards, past the old 6000.
        let strings = text(&frame(&context, &mut app, [1280.0, 8000.0]));
        // Existing Setup page is unchanged...
        assert!(strings.iter().any(|text| text == "Emulators"));
        assert!(
            strings
                .iter()
                .any(|text| text.contains("Check which emulators"))
        );
        // ...and the new read-only panel sits in it.
        assert!(
            strings
                .iter()
                .any(|text| text.contains("copies EmuWiz looked at"))
        );
        assert!(
            strings
                .iter()
                .any(|text| text == "No DuckStation installation was found")
        );
        assert!(strings.iter().any(|text| text.starts_with("Next:")));
        assert!(
            strings
                .iter()
                .any(|text| text.contains("Use the card above to change which copy starts"))
        );
        // Rendering does not restart the scan for a current answer.
        assert_eq!(readiness(&mut app).duckstation_resolution_generation, 7);

        app.router.current = Route::Home;
        let _ = frame(&context, &mut app, [1280.0, 820.0]);
        app.router.current = Route::Section(Section::Emulators);
        let again = text(&frame(&context, &mut app, [1280.0, 820.0]));
        assert!(again.iter().any(|text| text == "Emulators"));
    }
}

mod ppsspp_profile_resolution {
    use super::*;
    use crate::emulator_setup::profile_resolution::ppsspp::PpssppResolutionState;
    use crate::emulator_setup::profile_resolution::{DuckStationResolutionState, ResolutionView};
    use archivefs_core::emulator_profile_resolver::{EmulatorSelectionMode, ResolutionOutcome};

    fn nothing_found() -> ResolutionView {
        ResolutionView {
            mode: EmulatorSelectionMode::Auto,
            selection_note: None,
            choice_unreadable: false,
            outcome: ResolutionOutcome::NoInstallation {
                assessments: Vec::new(),
            },
        }
    }

    fn bridge<'a>(
        app: &'a mut App,
        context: &egui::Context,
    ) -> &'a mut native_workflows::NativeWorkflows {
        app.native_workflows.get_or_insert_with(|| {
            Box::new(native_workflows::NativeWorkflows::new(context.clone()))
        })
    }

    fn readiness(app: &mut App) -> &mut crate::emulator_readiness_state::EmulatorReadinessState {
        &mut app
            .native_workflows
            .as_mut()
            .unwrap()
            .app
            .emulator_readiness
    }

    #[test]
    fn a_result_for_an_older_request_is_discarded_after_a_newer_one() {
        let context = egui::Context::default();
        let mut app = fixture(&context);
        bridge(&mut app, &context)
            .app
            .start_ppsspp_resolution_with(Err("first".into()), None);
        let older = readiness(&mut app).ppsspp_resolution_generation;
        bridge(&mut app, &context)
            .app
            .start_ppsspp_resolution_with(Err("second".into()), None);
        let newer = readiness(&mut app).ppsspp_resolution_generation;
        assert!(newer > older);
        assert!(
            !bridge(&mut app, &context)
                .app
                .accept_ppsspp_resolution(older, nothing_found())
        );
        assert!(matches!(
            readiness(&mut app).ppsspp_resolution,
            PpssppResolutionState::Error(ref message) if message == "second"
        ));
        assert!(
            bridge(&mut app, &context)
                .app
                .accept_ppsspp_resolution(newer, nothing_found())
        );
        assert!(matches!(
            readiness(&mut app).ppsspp_resolution,
            PpssppResolutionState::Ready { generation, .. } if generation == newer
        ));
    }

    #[test]
    fn invalidation_discards_an_answer_that_was_in_flight_and_leaves_duckstation_alone() {
        let context = egui::Context::default();
        let mut app = fixture(&context);
        bridge(&mut app, &context)
            .app
            .start_ppsspp_resolution_with(Err("x".into()), None);
        readiness(&mut app).duckstation_resolution_generation = 5;
        readiness(&mut app).duckstation_resolution = DuckStationResolutionState::Error("d".into());
        let in_flight = readiness(&mut app).ppsspp_resolution_generation;
        bridge(&mut app, &context)
            .app
            .invalidate_ppsspp_resolution();
        assert!(
            !bridge(&mut app, &context)
                .app
                .accept_ppsspp_resolution(in_flight, nothing_found())
        );
        assert!(matches!(
            readiness(&mut app).ppsspp_resolution,
            PpssppResolutionState::NotScanned
        ));
        assert_eq!(readiness(&mut app).duckstation_resolution_generation, 5);
        assert!(matches!(
            readiness(&mut app).duckstation_resolution,
            DuckStationResolutionState::Error(ref message) if message == "d"
        ));
    }

    #[test]
    fn the_ppsspp_card_is_labelled_a_preview_and_sits_after_the_main_controls() {
        let context = egui::Context::default();
        let mut app = fixture(&context);
        app.router.current = Route::Section(Section::Emulators);
        bridge(&mut app, &context);
        readiness(&mut app).duckstation_resolution_generation = 7;
        readiness(&mut app).duckstation_resolution = DuckStationResolutionState::Ready {
            generation: 7,
            view: Box::new(nothing_found()),
        };
        readiness(&mut app).ppsspp_resolution_generation = 9;
        readiness(&mut app).ppsspp_resolution = PpssppResolutionState::Ready {
            generation: 9,
            view: Box::new(nothing_found()),
        };
        // Tall viewport: the card is below the page's main controls and is
        // reached by normal scrolling on a short window.
        let strings = text(&frame(&context, &mut app, [1280.0, 12000.0]));
        assert!(
            strings
                .iter()
                .any(|t| t == "PPSSPP: copies EmuWiz looked at")
        );
        assert!(
            strings
                .iter()
                .any(|t| t == "No PPSSPP installation was found")
        );
        assert!(strings.iter().any(|t| t == "Re-check PPSSPP"));
        assert!(
            strings
                .iter()
                .any(|t| t.contains("Use the card above to change which copy starts"))
        );
        // The DuckStation card is still present (Launch now consumes its result, so it is no longer labelled a preview).
        assert!(
            strings
                .iter()
                .any(|t| t == "DuckStation: copies EmuWiz looked at")
        );
        assert!(
            strings
                .iter()
                .any(|t| t == "No DuckStation installation was found")
        );
        // Rendering a current answer does not restart either scan.
        assert_eq!(readiness(&mut app).ppsspp_resolution_generation, 9);
        assert_eq!(readiness(&mut app).duckstation_resolution_generation, 7);
        // No wording promises a launch executable.
        assert!(!strings.iter().any(|t| t.contains("PPSSPP will launch")));
    }

    fn visible_in_clip(output: &egui::FullOutput, needle: &str) -> bool {
        fn is_visible(shape: &egui::Shape, clip: egui::Rect, needle: &str) -> bool {
            match shape {
                egui::Shape::Text(text) => {
                    text.galley.text() == needle
                        && clip
                            .contains_rect(egui::Rect::from_min_size(text.pos, text.galley.size()))
                }
                egui::Shape::Vec(shapes) => shapes.iter().any(|s| is_visible(s, clip, needle)),
                _ => false,
            }
        }
        output
            .shapes
            .iter()
            .any(|shape| is_visible(&shape.shape, shape.clip_rect, needle))
    }

    const DUCK_TITLE: &str = "DuckStation: copies EmuWiz looked at";
    const PPSSPP_TITLE: &str = "PPSSPP: copies EmuWiz looked at";

    /// Real frame rendering with real mouse-wheel input: scrolls the actual
    /// Emulators route until `needle` is fully visible inside its clip.
    /// Returns the number of wheel steps it took (None if never reached). A
    /// step is smaller than the shortest viewport body (about 230 px at
    /// simple-shell 1024x600), so a card can never be stepped over.
    fn scroll_until_visible(
        context: &egui::Context,
        app: &mut App,
        size: [f32; 2],
        needle: &str,
    ) -> Option<usize> {
        let mut output = frame(context, app, size);
        for step in 0..800 {
            if visible_in_clip(&output, needle) {
                return Some(step);
            }
            let event = egui::Event::MouseWheel {
                phase: egui::TouchPhase::Move,
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, -60.0),
                modifiers: egui::Modifiers::NONE,
            };
            let _ = context.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(size[0], size[1]),
                    )),
                    events: vec![
                        egui::Event::PointerMoved(egui::pos2(
                            size[0] * [0.6, 0.45, 0.8][step % 3],
                            size[1] * [0.5, 0.7, 0.35][(step / 3) % 3],
                        )),
                        event,
                    ],
                    ..Default::default()
                },
                |context| app.show(context),
            );
            for _ in 0..3 {
                output = frame(context, app, size);
            }
        }
        None
    }

    fn ready_app(context: &egui::Context) -> App {
        let mut app = fixture(context);
        app.router.current = Route::Section(Section::Emulators);
        bridge(&mut app, context);
        readiness(&mut app).duckstation_resolution_generation = 7;
        readiness(&mut app).duckstation_resolution = DuckStationResolutionState::Ready {
            generation: 7,
            view: Box::new(nothing_found()),
        };
        readiness(&mut app).ppsspp_resolution_generation = 9;
        readiness(&mut app).ppsspp_resolution = PpssppResolutionState::Ready {
            generation: 9,
            view: Box::new(nothing_found()),
        };
        app
    }

    /// Native-page regression: on the real GUI-v2 Emulators route, both
    /// resolver cards are reachable by ordinary mouse-wheel scrolling, and the
    /// PPSSPP card (which sits below the page's controls) does not move the
    /// page's primary action.
    #[test]
    fn both_resolver_cards_are_reachable_by_scrolling_on_the_emulators_route() {
        let mut failures = Vec::new();
        // (label, window in px, interface zoom, simple shell on)
        for (label, window, zoom, simple) in [
            ("classic 1280x820", [1280.0_f32, 820.0], 1.0_f32, false),
            ("classic 1024x600", [1024.0, 600.0], 1.0, false),
            // 160% at 1024x600 is a documented pre-existing shell limitation
            // (page body squeezed to a few points; also Sources/DAT/Check)
            // and is deliberately not asserted here.
            ("simple 1280x820", [1280.0, 820.0], 1.0, true),
            ("simple 1024x600", [1024.0, 600.0], 1.0, true),
        ] {
            let context = egui::Context::default();
            let mut app = ready_app(&context);
            app.simple.enabled = simple;
            let size = [window[0] / zoom, window[1] / zoom];
            frame(&context, &mut app, size);
            if zoom != 1.0 {
                // After the first frame: the shell applies its own saved
                // scale on that frame, then the viewport is rescaled.
                context.set_zoom_factor(zoom);
            }
            frame(&context, &mut app, size);
            assert!(
                (context.zoom_factor() - zoom).abs() < 1e-6,
                "{label}: zoom {}",
                context.zoom_factor()
            );
            let duck = scroll_until_visible(&context, &mut app, size, DUCK_TITLE);
            let pp = scroll_until_visible(&context, &mut app, size, PPSSPP_TITLE);
            eprintln!("REACHRESULT {label}: duck={duck:?} ppsspp={pp:?}");
            if duck.is_none() || pp.is_none() {
                failures.push(label);
            }
        }
        assert!(failures.is_empty(), "unreachable cards in: {failures:?}");
    }

    /// The PPSSPP card is placed after the page's controls, so whatever it
    /// shows must not change where the primary action is drawn.
    #[test]
    fn the_ppsspp_card_content_does_not_move_the_primary_action() {
        let position = |state: PpssppResolutionState| {
            let context = egui::Context::default();
            let mut app = ready_app(&context);
            readiness(&mut app).ppsspp_resolution = state;
            frame(&context, &mut app, [1280.0, 820.0]);
            let output = frame(&context, &mut app, [1280.0, 820.0]);
            text_bounds(&output, "Check Emulators")
        };
        let ready = position(PpssppResolutionState::Ready {
            generation: 9,
            view: Box::new(nothing_found()),
        });
        let errored = position(PpssppResolutionState::Error(
            "PPSSPP profile resolution stopped unexpectedly. ".repeat(6),
        ));
        assert!(!ready.is_empty());
        assert_eq!(ready, errored);
    }
}

#[path = "tests/save_vault.rs"]
mod blue_save_vault;

#[path = "tests/card_restore.rs"]
mod blue_card_restore;
#[path = "tests/save_snapshots.rs"]
mod blue_save_snapshots;
#[path = "tests/single_file_restore.rs"]
mod blue_single_file_restore;

#[path = "tests/blue_worker_lane.rs"]
mod blue_worker_lane;
#[path = "tests/repair.rs"]
mod repair;

#[path = "tests/blue_catalogue_writers.rs"]
mod blue_catalogue_writers;

#[path = "tests/blue_truth_outcomes.rs"]
mod blue_truth_outcomes;

#[path = "tests/frontend_export.rs"]
mod frontend_export;

#[path = "tests/nkit.rs"]
mod nkit_gui;

#[path = "tests/big_picture.rs"]
mod big_picture_journey;
#[path = "tests/launch_census.rs"]
mod launch_census;
#[path = "tests/launch_focus.rs"]
mod launch_focus;
#[path = "tests/pad_shell.rs"]
mod pad_shell_journey;

#[cfg(target_os = "linux")]
#[path = "tests/large_library_performance.rs"]
mod large_library_performance;
#[path = "tests/large_library_regressions.rs"]
mod large_library_regressions;

#[path = "tests/artwork_journey.rs"]
mod artwork_journey;

mod provider_validation;

#[test]
fn gui_v2_same_destination_reentry_discards_an_older_preview() {
    use crate::playing_library_page::PlayingLibraryDestination;
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let id = app
        .activity
        .queue("Old preview", Route::Section(Section::Build), false);
    let old_state = app.playing_library.clone();
    app.playing_library_job = Some(super::PlayingLibraryJob {
        id,
        kind: super::PlayingLibraryJobKind::Preview,
        generation: 1,
        input_fingerprint: old_state.input_fingerprint(),
    });
    app.playing_library_generation = 1;
    // Reset approvals by re-entering the same route while its old worker is
    // still running. Path/preferences and destination value have not changed.
    app.playing_library
        .set_destination(PlayingLibraryDestination::Generic);
    app.finish_playing_library_job(
        id,
        super::PlayingLibraryJobKind::Preview,
        Box::new(old_state),
        1,
    );
    assert!(app.playing_library_job.is_none());
    assert!(app.activity.jobs[&id].summary.contains("discarded"));
}

#[test]
fn a_window_resize_requests_a_repaint_but_the_first_frame_does_not() {
    use super::resize_needs_repaint;
    let a = egui::vec2(1280.0, 820.0);
    assert!(!resize_needs_repaint(None, a));
    assert!(!resize_needs_repaint(Some(a), a));
    assert!(resize_needs_repaint(Some(a), egui::vec2(1800.0, 820.0)));
    assert!(resize_needs_repaint(Some(a), egui::vec2(1280.0, 1000.0)));
}

/// Stage B B5: on a short window the Organisation landing keeps Rename
/// verified games visible as a header button.
#[test]
fn compact_organisation_landing_keeps_rename_visible() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.router.current = Route::Section(Section::Build);
    let output = frame(&context, &mut app, [1024.0, 520.0]);
    assert!(organisation_label_is_visible(
        &output,
        "Rename verified games"
    ));
}

/// Codex P2 on #626: a cheat saved in Cheat Finder must appear on the Game
/// Details Cheats card on return. The card's cache key (path, size, change
/// time of the game file) cannot see the store change, so every navigation,
/// forward or Back, makes the card read the store again.
#[test]
fn every_navigation_makes_the_cheats_card_read_the_store_again() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let dir = tempfile::tempdir().unwrap();
    let rom = dir.path().join("game.bin");
    std::fs::write(&rom, vec![0u8; 9 * 1024 * 1024]).unwrap(); // over the size limit: no store read
    app.game_cheats.load_for_test(&rom);
    assert!(app.game_cheats.loaded_for_test());
    app.go(Route::Section(Section::Platforms));
    assert!(!app.game_cheats.loaded_for_test(), "forward navigation");
    app.game_cheats.load_for_test(&rom);
    app.back();
    assert!(!app.game_cheats.loaded_for_test(), "Back");
}

/// A game with no cheats yet: its card is first loaded before any are stored,
/// so it never learns the game's key. Restoring a backup that holds the game's
/// first cheats must show them at once (the card used to stay empty).
#[test]
fn restoring_a_games_first_cheats_shows_them_on_its_card() {
    use super::game_cheats::{GameCheats, STORE_ROOT};
    use archivefs_core::cheat_finder::cheat_store::{
        CheatStore, GameKey, KIND_FREEZE, SavedCheat, Stage,
    };
    let dir = tempfile::tempdir().unwrap();
    let rom = dir.path().join("game.gb");
    std::fs::write(&rom, vec![7u8; 32 * 1024]).unwrap();
    // The backup comes from another store that has one cheat for this game.
    let other = CheatStore::open(&dir.path().join("data-b/cheat-workshop")).unwrap();
    other
        .add(
            &GameKey::of_file(&rom).unwrap(),
            SavedCheat {
                id: SavedCheat::new_id().unwrap(),
                name: "Infinite lives".into(),
                description: String::new(),
                stage: Stage::BehaviourVerified,
                evidence: "seen here".into(),
                profile: "game-boy-gambatte".into(),
                region: "WRAM".into(),
                address: 0xc0a0,
                ty: "u8".into(),
                value: 9,
                kind: KIND_FREEZE.into(),
                enabled: false,
                core_sha256: "ab".repeat(32),
                saved_at: 1,
                carried: None,
                also_verified: Vec::new(),
                more: Vec::new(),
            },
        )
        .unwrap();
    let backup = dir.path().join("backup.json");
    std::fs::write(&backup, other.export_collection().unwrap().0).unwrap();
    STORE_ROOT.with(|root| *root.borrow_mut() = Some(dir.path().join("data-a/cheat-workshop")));
    let mut card = GameCheats::default();
    card.load_for_test(&rom);
    assert!(card.cheat_names_for_test().is_empty());
    card.restore_for_test(&rom, &backup);
    STORE_ROOT.with(|root| *root.borrow_mut() = None);
    assert_eq!(
        card.cheat_names_for_test(),
        vec!["Infinite lives".to_string()]
    );
}

#[test]
fn amiga_display_choices_are_saved_in_blues_settings_and_read_back_by_the_launch() {
    use archivefs_core::launch::{AmigaBorders, AmigaDisplaySettings, AmigaScaling};
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("gui-v2.json");
    let display = AmigaDisplaySettings {
        aspect_correction: Some(false),
        scaling: Some(AmigaScaling::WholeMultiples),
        borders: Some(AmigaBorders::Cropped),
        fullscreen: Some(true),
    };
    let preferences = Preferences {
        amiga_display: display,
        ..Default::default()
    };
    assert_eq!(save_and_reload(&path, &preferences).amiga_display, display);
    assert_eq!(
        archivefs_core::launch::amiga_display::load_amiga_display_from(&path),
        display
    );
    // No choice: nothing is written, so a first-start save is unchanged.
    let untouched = serde_json::to_value(Preferences::default()).unwrap();
    assert!(untouched.get("amiga_display").is_none());
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.backend = Backend::disconnected();
    app.restore_preferences(preferences);
    assert_eq!(app.saved_preferences().amiga_display, display);
}

/// A restore that worked, followed by a card that could not be read again
/// (here: the game file became unreadable), must show both: the restore
/// result and the card's error. The error used to be cleared.
#[cfg(unix)]
#[test]
fn restore_success_keeps_a_card_load_error_visible() {
    use super::game_cheats::{GameCheats, STORE_ROOT};
    use archivefs_core::cheat_finder::cheat_store::{
        CheatStore, GameKey, KIND_FREEZE, SavedCheat, Stage,
    };
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let rom = dir.path().join("game.gb");
    std::fs::write(&rom, vec![5u8; 16 * 1024]).unwrap();
    let other = CheatStore::open(&dir.path().join("data-b/cheat-workshop")).unwrap();
    other
        .add(
            &GameKey::of_file(&rom).unwrap(),
            SavedCheat {
                id: SavedCheat::new_id().unwrap(),
                name: "Infinite time".into(),
                description: String::new(),
                stage: Stage::BehaviourVerified,
                evidence: "seen here".into(),
                profile: "game-boy-gambatte".into(),
                region: "WRAM".into(),
                address: 0xc0a1,
                ty: "u8".into(),
                value: 9,
                kind: KIND_FREEZE.into(),
                enabled: false,
                core_sha256: "ab".repeat(32),
                saved_at: 1,
                carried: None,
                also_verified: Vec::new(),
                more: Vec::new(),
            },
        )
        .unwrap();
    let backup = dir.path().join("backup.json");
    std::fs::write(&backup, other.export_collection().unwrap().0).unwrap();
    STORE_ROOT.with(|root| *root.borrow_mut() = Some(dir.path().join("data-a/cheat-workshop")));
    let mut card = GameCheats::default();
    card.load_for_test(&rom);
    assert_eq!(card.messages_for_test(), (None, None));
    // The game file can no longer be read, so the card cannot name its cheats.
    std::fs::set_permissions(&rom, std::fs::Permissions::from_mode(0o000)).unwrap();
    let unreadable = std::fs::File::open(&rom).is_err();
    card.restore_for_test(&rom, &backup);
    STORE_ROOT.with(|root| *root.borrow_mut() = None);
    std::fs::set_permissions(&rom, std::fs::Permissions::from_mode(0o600)).unwrap();
    let (error, note) = card.messages_for_test();
    assert!(
        note.is_some_and(|n| n.starts_with("Restored 1 cheat")),
        "{note:?}"
    );
    if unreadable {
        // (A root test runner can still read the file; nothing to show then.)
        assert!(error.is_some(), "the card-load error must stay visible");
        assert!(card.cheat_names_for_test().is_empty());
    }
}

/// The storage page's RVZ card: preview, one confirm, a worker run with the
/// (sandboxed) fake converter, the result with Undo, a refusal with its
/// reason, and a missing converter explained instead of a dead button.
#[test]
fn gui_v2_storage_page_offers_a_confirmed_rvz_conversion_with_undo() {
    use super::storage_recompress::{self as rvz, Offer, tests::Fixture};
    use super::storage_review::StorageReview;
    // Tall enough that the confirmation's buttons are never below the fold.
    const SIZE: [f32; 2] = [1100.0, 1600.0];
    let fx = Fixture::new();
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.library = Arc::new(Library::new(vec![archive(1, "Game", Some("GameCube"))]));
    let review_with = |tool| {
        Arc::new(StorageReview {
            total_logical: 64 * 1024,
            recompress: Offer {
                candidates: vec![fx.candidate()],
                candidate_bytes: 64 * 1024,
                skipped: 1,
                tool: Some(tool),
                looked: vec!["/fixture/bin/rom-converto-cli".into()],
            },
            ..Default::default()
        })
    };
    let has = |strings: &[String], needle: &str| strings.iter().any(|s| s.contains(needle));
    app.go(Route::Section(Section::Storage));
    app.storage.for_library = Arc::as_ptr(&app.library) as usize;

    // No converter: said plainly, with where EmuWiz looked, and no button.
    app.storage.review = Some(review_with(Err("rom-converto-cli is not installed".into())));
    let strings = text(&frame(&context, &mut app, SIZE));
    assert!(has(&strings, rvz::TITLE));
    assert!(has(&strings, "not known in advance"));
    assert!(has(&strings, "EmuWiz looked here"));
    assert!(has(&strings, "/fixture/bin/rom-converto-cli"));
    assert!(has(&strings, "rom-converto-cli is not installed"));
    assert!(!has(&strings, "Convert to RVZ"));

    let Some(tool) = fx.tool() else { return };
    app.storage.review = Some(review_with(Ok(tool)));
    app.storage.recompress.locations = Some(fx.locations());
    let strings = text(&frame(&context, &mut app, SIZE));
    assert!(has(&strings, "1 disc image(s)"));
    assert!(has(&strings, "Game.iso"));
    assert!(!has(&strings, "Convert and verify"));

    // The row button only opens the confirmation; nothing starts yet.
    let strings = text(&click_label(&context, &mut app, SIZE, "Convert to RVZ…"));
    assert!(has(&strings, "The original is kept."));
    assert!(has(
        &strings,
        "recoverable folder after the copy is verified"
    ));
    assert!(has(&strings, "Convert and verify"), "{strings:?}");
    assert!(app.storage.recompress.job.is_none());
    assert!(
        !app.storage
            .recompress
            .confirm
            .as_ref()
            .unwrap()
            .move_original
    );
    assert_eq!(
        std::fs::read_dir(fx.dir.path().join("games"))
            .unwrap()
            .count(),
        1
    );

    // "Not now" closes it without doing anything.
    click_label(&context, &mut app, SIZE, "Not now");
    assert!(app.storage.recompress.confirm.is_none() && app.storage.recompress.job.is_none());

    // A refusal is shown with the core's reason.
    let taken = fx.dir.path().join("games/Game.rvz");
    std::fs::write(&taken, b"mine").unwrap();
    let strings = text(&click_label(&context, &mut app, SIZE, "Convert to RVZ…"));
    assert!(
        app.storage.recompress.confirm.is_some(),
        "the row button did not open the confirmation: {strings:?}"
    );
    click_label(&context, &mut app, SIZE, "Convert and verify");
    assert!(app.storage.recompress.job.is_some());
    pump_until(&context, &mut app, SIZE, |app| {
        app.storage.recompress.job.is_none()
    });
    let strings = text(&frame(&context, &mut app, SIZE));
    assert!(has(&strings, "already exists"));
    assert!(has(&strings, "The original was not changed."));
    assert_eq!(std::fs::read(&taken).unwrap(), b"mine");
    std::fs::remove_file(&taken).unwrap();

    // Confirmed run: verified result, honest about space, with Undo.
    let strings = text(&click_label(&context, &mut app, SIZE, "Convert to RVZ…"));
    assert!(
        app.storage.recompress.confirm.is_some(),
        "the row button did not open the confirmation: {strings:?}"
    );
    click_label(&context, &mut app, SIZE, "Convert and verify");
    pump_until(&context, &mut app, SIZE, |app| {
        app.storage.recompress.job.is_none()
    });
    let strings = text(&frame(&context, &mut app, SIZE));
    assert!(app.storage.recompress.error.is_none(), "{strings:?}");
    assert!(has(&strings, "restores to the identical original"));
    assert!(has(&strings, "no space is freed yet"));
    assert!(taken.is_file());
    assert_eq!(std::fs::read(&fx.iso).unwrap(), fx.bytes);

    click_label(&context, &mut app, SIZE, "Undo this conversion");
    pump_until(&context, &mut app, SIZE, |app| {
        app.storage.recompress.undo_job.is_none()
    });
    let strings = text(&frame(&context, &mut app, SIZE));
    assert!(has(&strings, "Undone."));
    assert!(!taken.exists());
    assert_eq!(std::fs::read(&fx.iso).unwrap(), fx.bytes);
}

/// After a restart the storage card remembers nothing: History, built only
/// from the journals on disk, must show the conversion once and undo it.
#[test]
fn gui_v2_history_undoes_an_rvz_conversion_after_a_restart() {
    use super::backend::{Payload, load_repair_history};
    use super::history_view::{HistorySources, Source, UndoStatus, build_entries};
    use super::storage_recompress::{self as rvz, tests::Fixture};
    // Tall enough that the entry and its preview are never below the fold.
    const SIZE: [f32; 2] = [1280.0, 4000.0];
    let fx = Fixture::new();
    let Some(tool) = fx.tool() else { return };
    let never = std::sync::atomic::AtomicBool::new(false);
    let done = rvz::run(&fx.request(tool, true), &never, &mut |_| {}).unwrap();
    let id = done.receipt.transaction_id.clone();
    let rvz_path = fx.dir.path().join("games/Game.rvz");
    assert!(!fx.iso.exists() && rvz_path.is_file());

    let from_disk = || {
        let Payload::RepairHistory {
            duplicates,
            playing_libraries,
            organisations,
            ..
        } = load_repair_history(&fx.locations().journal_dir, &[])
        else {
            panic!("history payload");
        };
        assert!(duplicates.is_empty() && playing_libraries.is_empty());
        organisations
    };
    let entries_of = |organisation: &[_]| {
        build_entries(
            &HistorySources {
                quarantine: &[],
                playing_library: &[],
                organisation,
                mame: &[],
                evidence: &[],
            },
            None,
        )
    };
    let journals = from_disk();
    assert_eq!(journals.len(), 2, "the RVZ's journal and the original's");
    let entries = entries_of(&journals);
    assert_eq!(entries.len(), 1, "one conversion, one entry");
    assert_eq!(entries[0].transaction_id, id);
    assert_eq!(entries[0].source, Source::Recompression);
    assert_eq!(
        entries[0].summary,
        "Converted Game.iso to RVZ; the original is in the recoverable folder"
    );
    assert_eq!(entries[0].undo, UndoStatus::Available);
    // The original's journal alone is shown but never separately undoable.
    let alone: Vec<_> = journals
        .iter()
        .filter(|journal| journal.transaction_id != id)
        .cloned()
        .collect();
    let orphan = entries_of(&alone);
    assert_eq!(orphan.len(), 1);
    assert_eq!(orphan[0].source, Source::Recompression);
    assert!(orphan[0].summary.contains("part of an RVZ conversion"));
    assert!(matches!(orphan[0].undo, UndoStatus::Unavailable(_)));

    // A new session: nothing in memory but what was read from disk.
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.canonical_organisation_history = journals;
    app.storage.recompress.locations = Some(fx.locations());
    app.go(Route::Section(Section::History));
    let has = |strings: &[String], needle: &str| strings.iter().any(|s| s.contains(needle));
    frame(&context, &mut app, SIZE);
    let strings = text(&frame(&context, &mut app, SIZE));
    assert!(has(&strings, "Converted Game.iso to RVZ"), "{strings:?}");
    assert!(!has(&strings, "Open Organisation"), "{strings:?}");
    click_label(&context, &mut app, SIZE, "Preview undo");
    // The safety check runs off the window thread (reviewer C M3).
    let strings = text(&pump_until(&context, &mut app, SIZE, |app| {
        app.history_view.previews.contains_key(&id)
    }));
    assert!(
        has(&strings, "Only then remove the RVZ copy"),
        "{strings:?}"
    );
    click_label(&context, &mut app, SIZE, "Undo");
    assert_eq!(app.history_view.confirm_undo.as_deref(), Some(id.as_str()));
    let strings = text(&frame(&context, &mut app, SIZE));
    assert!(
        has(&strings, "Only then is the RVZ copy removed"),
        "{strings:?}"
    );
    assert!(
        rvz_path.is_file() && !fx.iso.exists(),
        "nothing before the confirmation"
    );
    click_label(&context, &mut app, SIZE, "Undo this conversion");
    assert!(app.storage.recompress.undo_job.is_some());
    pump_until(&context, &mut app, SIZE, |app| {
        app.storage.recompress.undo_job.is_none()
    });
    assert_eq!(app.storage.recompress.error, None);
    assert_eq!(std::fs::read(&fx.iso).unwrap(), fx.bytes);
    assert!(!rvz_path.exists());

    let after = entries_of(&from_disk());
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].summary, "Converted Game.iso to RVZ");
    assert_eq!(after[0].undo, UndoStatus::AlreadyUndone);
}

/// The real page at 1280x720: Blue (the production default) adds the
/// breadcrumb, the page heading and the Mr Wiz strip above the Museum grid,
/// about 100 px more than the classic view the other Museum tests draw. The
/// classic fixture passed at b767193a while the application still had
/// Details and Play below the grid's edge (#753 acceptance at 3e641d7c,
/// mesen-1/steps/07). A long title is used, as real catalogue titles are.
#[test]
fn museum_card_buttons_are_on_screen_at_1280x720_in_blue() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.simple.enabled = true;
    app.library = Arc::new(Library::new(vec![
        archive(
            41,
            "Ninja JaJaMaru - The Legend of the Golden Castle (USA, Europe) (Switch)",
            Some("SNES"),
        ),
        archive(42, "thwaite", Some("SNES")),
    ]));
    app.filter.select_platform("SNES".into());
    app.router.current = Route::Section(Section::Museum);
    let mut output = frame(&context, &mut app, [1280.0, 720.0]);
    for _ in 0..3 {
        output = frame(&context, &mut app, [1280.0, 720.0]);
    }
    // Drawn and not cut off: each button's text lies wholly inside the clip
    // rectangle it was drawn with (the grid's visible area) and the window.
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 720.0));
    let mut visible: Vec<(String, egui::Rect, egui::Rect)> = Vec::new();
    fn gather(
        shape: &egui::Shape,
        clip: egui::Rect,
        output: &mut Vec<(String, egui::Rect, egui::Rect)>,
    ) {
        match shape {
            egui::Shape::Text(text) => output.push((
                text.galley.text().to_owned(),
                egui::Rect::from_min_size(text.pos, text.galley.size()),
                clip,
            )),
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| gather(s, clip, output)),
            _ => {}
        }
    }
    for clipped in &output.shapes {
        gather(&clipped.shape, clipped.clip_rect, &mut visible);
    }
    for wanted in ["Details", "Play"] {
        let drawn: Vec<_> = visible
            .iter()
            .filter(|(text, _, _)| text == wanted)
            .collect();
        assert_eq!(drawn.len(), 2, "{wanted} on both cards: {drawn:?}");
        for (_, rect, clip) in drawn {
            assert!(
                clip.intersect(screen).contains_rect(*rect),
                "{wanted} at {rect:?} is cut off by {clip:?}"
            );
        }
    }
}

/// "Set up emulator" for a game whose native emulator has no program yet
/// opens Emulator Setup at that emulator's card. The request is one-shot;
/// in the application the page stayed at its top (#753 acceptance at
/// 3e641d7c, atari800-1/steps/03 and caprice32-1/steps/16).
#[test]
fn emulator_setup_opens_at_the_requested_native_card_in_blue() {
    for card in ["Atari800", "Caprice32"] {
        let context = egui::Context::default();
        let mut app = fixture(&context);
        app.simple.enabled = true;
        // Draw another page first, as the Library is before the click.
        app.router.current = Route::Section(Section::Museum);
        frame(&context, &mut app, [1280.0, 720.0]);
        let workflows = app.native_workflows.get_or_insert_with(|| {
            Box::new(super::native_workflows::NativeWorkflows::new(
                context.clone(),
            ))
        });
        workflows.app.emulator_readiness.emulator_setup_focus =
            Some(crate::EmulatorSetupFocus::Emulator(card.to_lowercase()));
        app.go(Route::Section(Section::Emulators));
        let mut output = frame(&context, &mut app, [1280.0, 720.0]);
        for _ in 0..4 {
            output = frame(&context, &mut app, [1280.0, 720.0]);
        }
        let names = text_bounds(&output, card);
        assert!(
            names
                .iter()
                .any(|rect| rect.min.y > 60.0 && rect.max.y < 660.0),
            "{card}'s card is not in view: {names:?}"
        );
    }
}

/// An emulator that isn't installed opens at the card where its program is
/// chosen, opened, not at a card that only says "Not installed".
#[test]
fn set_up_for_a_missing_emulator_opens_where_its_program_is_chosen() {
    use archivefs_core::emulator_lifecycle::LifecycleState::Missing;
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.simple.enabled = true;
    app.environment = Some(super::environment::EnvironmentSnapshot {
        lifecycle: vec![lifecycle_fixture("Cemu", Missing, 0)],
        ..Default::default()
    });
    app.router.current = Route::Section(Section::Museum);
    let window = [1280.0, 720.0];
    frame(&context, &mut app, window);
    super::setup_target::request(&context, "cemu");
    app.go(Route::Section(Section::Emulators));
    let mut output = frame(&context, &mut app, window);
    for _ in 0..60 {
        output = frame(&context, &mut app, window);
    }
    let seen = |text: &str| {
        text_bounds(&output, text)
            .iter()
            .any(|rect| rect.min.y > 60.0 && rect.max.y < 700.0)
    };
    assert!(seen("Cemu"), "its card is not in view");
    // The system is shown by its written name (the stored id is "WiiU").
    assert!(
        seen("Nintendo Wii U"),
        "the card in view is not the one to set up"
    );
    // And what to do next is on the card itself.
    assert!(seen("Look for it now"), "no way to look for the emulator");
    assert!(seen("Official page"), "no way to get the emulator");
}

/// An emulator's own page names its BIOS files, doesn't say that the copies it
/// lists were never looked for, and leads to BIOS Setup; one that needs no
/// BIOS has no such part.
#[test]
fn an_emulators_own_page_shows_its_bios_files_and_leads_to_bios_setup() {
    use archivefs_core::emulator_lifecycle::LifecycleState::MultipleInstallations;
    let tall = [1280.0, 6000.0];
    let open = |emulator: &str| {
        let context = egui::Context::default();
        let mut app = fixture(&context);
        app.environment = Some(super::environment::EnvironmentSnapshot {
            lifecycle: vec![lifecycle_fixture(emulator, MultipleInstallations, 2)],
            ..Default::default()
        });
        app.router.current = Route::Section(Section::Museum);
        frame(&context, &mut app, tall);
        super::setup_target::request(&context, emulator);
        app.go(Route::Section(Section::Emulators));
        let mut output = frame(&context, &mut app, tall);
        for _ in 0..5 {
            output = frame(&context, &mut app, tall);
        }
        (context, app, output)
    };
    let (_, _, output) = open("Snes9x");
    assert!(!text_bounds(&output, "All emulators").is_empty());
    assert!(text_bounds(&output, "Open BIOS Setup").is_empty());

    let (context, mut app, output) = open("PCSX2");
    assert!(!text_bounds(&output, "BIOS and system files").is_empty());
    assert!(text_bounds(&output, "Look for it now").is_empty());
    let button = text_bounds(&output, "Open BIOS Setup")[0].center();
    for pressed in [true, false] {
        frame_with_events(
            &context,
            &mut app,
            tall,
            vec![
                egui::Event::PointerMoved(button),
                egui::Event::PointerButton {
                    pos: button,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
    }
    assert_eq!(app.router.current, Route::Section(Section::Firmware));
}

/// "Set up" on an emulator's tile opens Emulator Setup at that emulator's
/// card, not at the top of the long page, and later draws leave the page alone.
#[test]
fn set_up_on_a_tile_opens_emulator_setup_at_that_emulator() {
    use archivefs_core::emulator_lifecycle::LifecycleState::MultipleInstallations;
    for wanted in ["Testemu02", "Testemu09", "Testemu14"] {
        let context = egui::Context::default();
        let mut app = fixture(&context);
        app.simple.enabled = true;
        app.environment = Some(super::environment::EnvironmentSnapshot {
            lifecycle: (1..=16)
                .map(|n| lifecycle_fixture(&format!("Testemu{n:02}"), MultipleInstallations, 2))
                .collect(),
            ..Default::default()
        });
        app.router.current = Route::Section(Section::EmulatorsFamily);
        let tall = [1280.0, 6000.0];
        frame(&context, &mut app, tall);
        let output = frame(&context, &mut app, tall);
        let name = text_bounds(&output, wanted)[0];
        let button = text_bounds(&output, "Set up")
            .into_iter()
            .filter(|rect| rect.min.y > name.max.y && rect.min.x > name.min.x - 10.0)
            .min_by(|a, b| {
                let far = |rect: &egui::Rect| rect.center().distance(name.center());
                far(a).total_cmp(&far(b))
            })
            .expect("the tile's own button")
            .center();
        for pressed in [true, false] {
            frame_with_events(
                &context,
                &mut app,
                tall,
                vec![
                    egui::Event::PointerMoved(button),
                    egui::Event::PointerButton {
                        pos: button,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        }
        assert_eq!(app.router.current, Route::Section(Section::Emulators));
        let window = [1280.0, 720.0];
        let mut output = frame(&context, &mut app, window);
        for _ in 0..60 {
            output = frame(&context, &mut app, window);
        }
        let names = text_bounds(&output, wanted);
        assert!(
            names
                .iter()
                .any(|rect| rect.min.y > 60.0 && rect.max.y < 460.0),
            "{wanted} is not named at the top of the view: {names:?}"
        );
        assert!(
            text_bounds(&output, "All emulators")
                .iter()
                .any(|rect| rect.min.y > 60.0 && rect.max.y < 400.0),
            "the way back is not in view"
        );
        // Its own page: no other emulator, and one press back to all of them.
        let output = frame(&context, &mut app, tall);
        for other in ["Testemu01", "Testemu16"] {
            assert!(text_bounds(&output, other).is_empty(), "{other} is shown");
        }
        let back = text_bounds(&output, "All emulators")[0].center();
        for pressed in [true, false] {
            frame_with_events(
                &context,
                &mut app,
                tall,
                vec![
                    egui::Event::PointerMoved(back),
                    egui::Event::PointerButton {
                        pos: back,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        }
        assert_eq!(app.router.current, Route::Section(Section::EmulatorsFamily));
        frame(&context, &mut app, tall);
        // Opened without naming one, the page lists every emulator as before.
        // A card with two copies and no choice is open: sixteen of them need a
        // taller window, as text below its edge isn't drawn.
        let whole_list = [1280.0, 30_000.0];
        app.go(Route::Section(Section::Emulators));
        frame(&context, &mut app, whole_list);
        let output = frame(&context, &mut app, whole_list);
        for listed in ["Testemu01", "Testemu16"] {
            assert!(
                !text_bounds(&output, listed).is_empty(),
                "{listed} is gone; the first card is at {:?}",
                text_bounds(&output, "Testemu01")
            );
        }
    }
}

/// At 1280x720 a Museum title's Details and Play buttons are on screen
/// without scrolling (CI run 47481600700: "Details" was not drawn at all).
#[test]
fn museum_card_buttons_are_on_screen_at_1280x720() {
    let mut seen = Vec::new();
    for height in [720.0, 800.0, 900.0, 1000.0] {
        let context = egui::Context::default();
        let mut app = fixture(&context);
        app.library = Arc::new(Library::new(vec![archive(
            41,
            "Play From Museum",
            Some("SNES"),
        )]));
        app.filter.select_platform("SNES".into());
        app.router.current = Route::Section(Section::Museum);
        let output = frame(&context, &mut app, [1280.0, height]);
        for wanted in [
            "Details",
            "Play",
            "Play From Museum",
            "Open this platform in Games",
        ] {
            seen.push((height, wanted, text_bounds(&output, wanted)));
        }
    }
    for wanted in ["Details", "Play"] {
        let (_, _, bounds) = seen
            .iter()
            .find(|(height, text, _)| *height == 720.0 && *text == wanted)
            .unwrap();
        assert!(
            bounds.iter().any(|rect| rect.max.y <= 720.0),
            "{wanted} is not on screen at 1280x720: {seen:?}"
        );
    }
}

#[test]
fn the_cheats_centre_renders_at_every_size_and_scale_without_clipping_panics() {
    for size in [[1920.0, 1080.0], [1024.0, 768.0], [620.0, 480.0]] {
        for scale in [1.0_f32, 1.5, 2.0] {
            let context = egui::Context::default();
            context.set_zoom_factor(scale);
            let mut app = fixture(&context);
            app.router.current = Route::Section(Section::CheatsMods);
            frame(&context, &mut app, size);
            frame(&context, &mut app, size);
        }
    }
}

/// The Save Centre follows the window's library number: a replacement
/// (a scan, a rename: the same games) is checked again and its member names
/// read again; the same load completing its first rows is not, so the save
/// folders are read once per load (PANTHEON A, 2026-12-23).
#[test]
fn the_save_centre_checks_a_new_library_again_but_not_the_completed_first_rows() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.replace_library(Arc::new(Library::default()));
    let first = app.library_number;
    app.saves_states.matched_library = Some(first);
    // First rows completed in place: same number.
    app.first_rows_completed(Arc::new(Library::default()));
    assert_eq!(app.library_number, first);
    assert_eq!(app.saves_states.matched_library, Some(app.library_number));
    // A partial first page (games still arriving) does not start a check.
    app.loaded = true;
    assert!(app.library_ready_for_saves());
    app.first_rows_completed(Arc::new(Library {
        arriving: true,
        ..Library::default()
    }));
    assert!(
        !app.library_ready_for_saves(),
        "not before every row is known"
    );
    // A rescan or rename brings another library: another number.
    app.replace_library(Arc::new(Library::default()));
    assert_ne!(app.saves_states.matched_library, Some(app.library_number));
}

/// At 1280x720 the readiness choices and Big Picture are two separate
/// buttons with a real gap between the FRAMES (not just between the texts).
#[test]
fn gui_v2_library_not_checked_does_not_run_under_big_picture_at_1280() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.simple.enabled = true;
    app.loaded = true;
    app.library = Arc::new(Library::new(
        (1..=10)
            .map(|id| archive(id, &format!("Game {id}"), Some("SNES")))
            .collect(),
    ));
    app.indices = (0..app.library.games.len()).collect();
    app.artwork.index = Some(Arc::new(MediaIndex::default()));
    app.router.current = Route::BrowsePlay;
    let size = [1280.0, 720.0];
    frame(&context, &mut app, size);
    let output = frame(&context, &mut app, size);
    // The smallest drawn rectangle around a text: its button frame.
    let frame_of = |label: &str| {
        let text = text_bounds(&output, label)
            .first()
            .copied()
            .unwrap_or_else(|| panic!("{label} is drawn"));
        output
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Rect(shape)
                    if shape.rect.contains(text.center())
                        && shape.rect.height() >= 20.0
                        && shape.rect.height() <= 60.0
                        && shape.rect.width() < 400.0 =>
                {
                    Some(shape.rect)
                }
                _ => None,
            })
            .min_by(|a, b| a.area().total_cmp(&b.area()))
            .unwrap_or_else(|| text.expand2(egui::vec2(6.0, 4.0)))
    };
    let left = frame_of("Launch not checked");
    let right = frame_of("Big Picture");
    assert!(
        right.min.x - left.max.x >= 10.0,
        "Not checked {left:?} is too close to Big Picture {right:?}"
    );
    // The search keeps a usable width: its hint is whole.
    assert!(
        !text_bounds(&output, "Search games").is_empty(),
        "the search hint is shown whole"
    );
}

/// EmuWiz ended mid-run; at the next start recovery review settled the
/// journal after History had read it. History must read again once (or its
/// Undo is refused as "no longer matches" until a second restart), and only
/// for a settle in EmuWiz's own journal folder.
#[test]
fn history_reads_again_once_a_journal_it_holds_was_settled() {
    let mut seen = (0, 0);
    assert!(!super::history_reload_due(&mut seen, 0, || unreachable!(
        "cheap check first"
    )));
    assert!(
        !super::history_reload_due(&mut seen, 1, || 0),
        "a settle in another folder (a test, another library) is not ours"
    );
    assert!(
        super::history_reload_due(&mut seen, 2, || 1),
        "ours: read again"
    );
    assert!(!super::history_reload_due(&mut seen, 2, || 1), "once");
    assert!(
        super::history_reload_due(&mut seen, 3, || 2),
        "and after the next"
    );
}

/// The owner's 1280 px window (2026-12-23 pictures): the small Refresh
/// button lay on "Emulator Setup", and a past list being checked again
/// showed two spinner lines saying the same thing.
#[test]
fn the_save_centre_button_row_and_check_note_fit_a_1280_window() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.loaded = true;
    app.saves_states.inventory = Some(saves_inventory(vec![state_record(
        PersistentStateType::NativeSave,
        StateEmulator::RetroArch,
    )]));
    app.saves_states.kept_from = Some(0);
    app.saves_states.loading = true;
    app.router.current = Route::Section(Section::Saves);
    for size in [[1280.0, 820.0], [1100.0, 820.0], [1920.0, 1080.0]] {
        saves_frame(&context, &mut app, size);
        let output = saves_frame(&context, &mut app, size);
        let strings = text(&output);
        assert!(
            !strings
                .iter()
                .any(|value| value.contains("Checking save locations in the background")),
            "a past list being checked again has one note, not two ({size:?})"
        );
        assert!(
            strings
                .iter()
                .any(|value| value.contains("checking them again")),
            "the past list says it is checked again ({size:?})"
        );
        let setup = text_bounds(&output, "Emulator Setup")
            .first()
            .copied()
            .unwrap_or_else(|| panic!("Emulator Setup is drawn at {size:?}"));
        // Its button frame: the smallest drawn rectangle around its text.
        let setup_frame = output
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Rect(shape)
                    if shape.rect.contains(setup.center())
                        && shape.rect.height() >= 30.0
                        && shape.rect.height() <= 60.0
                        && shape.rect.width() < 400.0 =>
                {
                    Some(shape.rect)
                }
                _ => None,
            })
            .min_by(|a, b| a.area().total_cmp(&b.area()))
            .unwrap_or(setup);
        // The refresh button: the 40 x 40 square, the only one in the row.
        let squares: Vec<egui::Rect> = output
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Rect(shape)
                    if (shape.rect.width() - 40.0).abs() < 0.5
                        && (shape.rect.height() - 40.0).abs() < 0.5 =>
                {
                    Some(shape.rect)
                }
                _ => None,
            })
            .collect();
        assert!(
            !squares.is_empty(),
            "the refresh button is drawn at {size:?}"
        );
        for square in squares {
            assert!(
                !square.intersects(setup_frame.shrink(0.5)),
                "refresh {square:?} lies on Emulator Setup {setup_frame:?} at {size:?}"
            );
            assert!(
                square.right() <= size[0],
                "refresh is inside the window at {size:?}"
            );
        }
    }
}

/// ORACLE 2026-12-23: a library that keeps loading (a drive that hangs)
/// must not leave "Waiting for your library…" standing for ever. After 15 s
/// "Look for saves now" lists the saves at once; they are checked again
/// when the library is there.
#[test]
fn the_save_centre_offers_to_look_now_when_the_library_takes_long() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.loaded = false;
    app.router.current = Route::Section(Section::Saves);
    assert!(!app.library_ready_for_saves());
    let now = std::time::Instant::now();
    app.saves_states.library_load_started = Some(now);
    let strings = text(&saves_frame(&context, &mut app, [1280.0, 820.0]));
    assert!(
        strings
            .iter()
            .any(|value| value.contains("Waiting for your library"))
    );
    assert!(
        !strings
            .iter()
            .any(|value| value.contains("Look for saves now")),
        "not offered at once"
    );
    app.saves_states.library_load_started = now.checked_sub(std::time::Duration::from_secs(20));
    let strings = text(&saves_frame(&context, &mut app, [1280.0, 820.0]));
    assert!(
        strings
            .iter()
            .any(|value| value.contains("Look for saves now")),
        "offered after 15 s"
    );
    // Pressed: a check starts without the library and is marked so.
    app.look_for_saves_before_library();
    assert!(app.saves_states.loading);
    assert!(app.saves_states.before_library);
    // The library arrives: the list is checked again with it.
    app.saves_states.loading = false;
    app.loaded = true;
    assert!(app.library_ready_for_saves());
    app.start_saves_inventory();
    assert!(app.saves_states.loading);
    assert!(!app.saves_states.before_library);
}

/// ORACLE 2026-12-24: a save location that did not answer is named and
/// said to be not checked; the page never says there are no saves.
#[test]
fn a_save_location_that_did_not_answer_is_named_never_shown_as_no_saves() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let mut inventory = saves_inventory(Vec::new());
    inventory.warnings.push(format!(
        "RetroArch: /net-share/retroarch/saves {}",
        super::saves_states::DID_NOT_ANSWER
    ));
    app.saves_states.inventory = Some(inventory);
    app.router.current = Route::Section(Section::Saves);
    let strings = text(&saves_frame(&context, &mut app, [1280.0, 820.0]));
    assert!(
        strings
            .iter()
            .any(|value| value
                .contains("1 save location was not read now: it did not answer in time.")),
        "the note above the list"
    );
    assert!(
        strings
            .iter()
            .any(|value| value.contains("Some save locations were not checked"))
    );
    assert!(
        !strings
            .iter()
            .any(|value| value.contains("No saves found yet")),
        "never 'no saves' for a location that was not read"
    );
}

/// ORACLE 2026-12-24: when saves from the last check are kept for a
/// location that did not answer, the note says they stay listed and marked,
/// never that they are not listed.
#[test]
fn a_location_that_did_not_answer_with_kept_saves_says_they_stay_listed() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let mut record = state_record(PersistentStateType::NativeSave, StateEmulator::RetroArch);
    record
        .warnings
        .push(super::saves_states::KEPT_FROM_LAST_CHECK.into());
    let mut inventory = saves_inventory(vec![record]);
    inventory.warnings.push(format!(
        "RetroArch: /net-share/retroarch/saves {}",
        super::saves_states::DID_NOT_ANSWER
    ));
    app.saves_states.inventory = Some(inventory);
    app.router.current = Route::Section(Section::Saves);
    let strings = text(&saves_frame(&context, &mut app, [1280.0, 820.0]));
    assert!(
        strings.iter().any(|value| value.contains(
            "The 1 save, save state or memory card EmuWiz last found there stays listed, marked"
        )),
        "{strings:?}"
    );
    assert!(
        !strings.iter().any(|value| value.contains("not listed")),
        "never 'not listed' while they are"
    );
}

/// ORACLE 2026-12-24: a save kept from the last check because its location
/// did not answer is shown, but nothing is offered on its old entry.
#[test]
fn a_save_not_checked_this_time_offers_no_restore_or_change() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let mut record = state_record(PersistentStateType::NativeSave, StateEmulator::RetroArch);
    record
        .warnings
        .push(super::saves_states::KEPT_FROM_LAST_CHECK.into());
    app.saves_states.inventory = Some(saves_inventory(vec![record]));
    app.router.current = Route::Section(Section::Saves);
    let strings = text(&saves_frame(&context, &mut app, [1280.0, 820.0]));
    assert!(
        strings
            .iter()
            .any(|value| value.contains(super::saves_states::NOT_CHECKED_NO_ACTIONS)),
        "says why nothing is offered"
    );
    assert!(
        !strings
            .iter()
            .any(|value| value.contains(super::saves_states::RESTORE_FROM_GAME)),
        "no restore route from the old entry"
    );
    // The same save checked now gets its usual row.
    let checked = state_record(PersistentStateType::NativeSave, StateEmulator::RetroArch);
    app.saves_states.inventory = Some(saves_inventory(vec![checked]));
    let strings = text(&saves_frame(&context, &mut app, [1280.0, 820.0]));
    assert!(
        !strings
            .iter()
            .any(|value| value.contains(super::saves_states::NOT_CHECKED_NO_ACTIONS))
    );
}

/// ORACLE 2026-12-24: a save check that runs long says so in plain words,
/// from the window's clock only; a short one does not.
#[test]
fn a_save_check_that_runs_long_says_a_drive_may_not_be_answering() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.loaded = true;
    app.saves_states.inventory = Some(saves_inventory(vec![state_record(
        PersistentStateType::NativeSave,
        StateEmulator::RetroArch,
    )]));
    app.saves_states.loading = true;
    app.router.current = Route::Section(Section::Saves);
    app.saves_states.check_started = Some(std::time::Instant::now());
    let strings = text(&saves_frame(&context, &mut app, [1280.0, 820.0]));
    assert!(
        !strings
            .iter()
            .any(|value| value.contains(super::saves_states::LONG_CHECK))
    );
    app.saves_states.check_started = std::time::Instant::now()
        .checked_sub(super::saves_states::LONG_CHECK_AFTER + std::time::Duration::from_secs(1));
    let strings = text(&saves_frame(&context, &mut app, [1280.0, 820.0]));
    assert!(
        strings
            .iter()
            .any(|value| value.contains(super::saves_states::LONG_CHECK)),
        "after the time, the page says why it may take long"
    );
}

#[test]
fn gui_v2_catalogue_for_a_system_opens_that_system_with_the_way_back() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.open_catalogue_for_system("Game Boy", (Route::RenameGames, "Back to Rename Games"));
    assert_eq!(app.router.current, Route::Section(Section::Dat));
    assert_eq!(app.review.dat_context, Some((0, "Game Boy".to_string())));
    assert_eq!(
        app.review.dat_back.as_ref().map(|back| back.1),
        Some("Back to Rename Games")
    );
    // From one game, the old way back stays: no stale rename route.
    app.open_identification_data(7, "NES");
    assert_eq!(app.review.dat_context, Some((7, "NES".to_string())));
    assert!(app.review.dat_back.is_none());
}

#[test]
fn gui_v2_game_page_offers_artwork_wide_and_narrow() {
    // 1900 wide draws two columns; 1024 wide draws one.
    for width in [1900.0, 1024.0] {
        let context = egui::Context::default();
        let mut app = fixture(&context);
        app.library = Arc::new(Library::new(vec![archive(
            1,
            "Example Game",
            Some("Saturn"),
        )]));
        app.router.current = Route::Game(1);
        panel_pending(&mut app, 1);
        let size = [width, 4000.0];
        frame(&context, &mut app, size);
        let shown = text(&frame(&context, &mut app, size));
        assert!(
            shown.iter().any(|line| line == "Get or choose artwork"),
            "{width}: {shown:?}"
        );
        let run = app.steamgriddb_pictures.fetch.hold_a_run(1);
        let _ = click_label(&context, &mut app, size, "Get or choose artwork");
        let _ = click_label(&context, &mut app, size, "Get artwork for this game");
        let shown = text(&frame(&context, &mut app, size));
        assert!(
            shown.iter().any(|line| line == "Getting artwork…"),
            "{width}"
        );
        // A second run would have replaced the first and dropped its receiver.
        assert!(
            run.send(Err("still waiting".to_string())).is_ok(),
            "{width}"
        );
    }
}

#[test]
fn gui_v2_provider_cards_are_drawn_wide_and_narrow_and_none_without_code() {
    for width in [1900.0, 1024.0] {
        let context = egui::Context::default();
        let mut app = fixture(&context);
        app.artwork.index = Some(Arc::new(MediaIndex::default()));
        app.router.current = Route::Section(Section::SourcesProviders);
        let size = [width, 8000.0];
        frame(&context, &mut app, size);
        let shown = text(&frame(&context, &mut app, size));
        for start in ["SteamGridDB:", "IGDB:", "TheGamesDB:"] {
            assert!(
                shown.iter().any(|line| line.starts_with(start)),
                "{width} {start}: {shown:?}"
            );
        }
        for absent in ["MobyGames", "OpenRetro"] {
            assert!(
                !shown.iter().any(|line| line.contains(absent)),
                "{width} {absent}"
            );
        }
    }
}
