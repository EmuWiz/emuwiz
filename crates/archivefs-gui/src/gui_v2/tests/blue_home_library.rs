//! EmuWiz Blue Home, Library and Browse & Play (Batch 3), rendered through the
//! real `App::show`. Presentation only: every assertion is about what is
//! painted and where a click leads; nothing here may start work or launch.
use super::*;
use crate::gui_v2::home_blue::{
    FIRST_RUN_TITLE, HOME_TILES,
    front::{ACTIONS, EXPLORE_TOOLS, HERO_TITLE, OPEN_LIBRARY, RECENTLY_PLAYED},
};
use crate::gui_v2::library::ReadinessFilter;

const DESKTOP: [f32; 2] = [1672.0, 941.0];
const COMPACT: [f32; 2] = [1024.0, 600.0];
/// Tall enough that the whole of Home is painted.
const WHOLE_PAGE: [f32; 2] = [1672.0, 2600.0];

fn blue_app(context: &egui::Context, games: Vec<PersistedArchive>) -> App {
    let mut app = fixture(context);
    app.simple.enabled = true;
    app.library = Arc::new(Library::new(games));
    app.loaded = true;
    app
}

fn shown(context: &egui::Context, app: &mut App, size: [f32; 2]) -> Vec<String> {
    frame(context, app, size);
    text(&frame(context, app, size))
}

fn has(strings: &[String], wanted: &str) -> bool {
    strings.iter().any(|value| value == wanted)
}

fn click(context: &egui::Context, app: &mut App, size: [f32; 2], point: egui::Pos2) {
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
}

/// Where the page starts: the right edge the sidebar really painted to.
fn page_left(context: &egui::Context) -> f32 {
    crate::gui_v2::nav_groups::sidebar_edge(context).expect("the sidebar is shown")
}

fn games() -> Vec<PersistedArchive> {
    (1..=12)
        .map(|id| archive(id, &format!("Blue Fixture {id:02}"), Some("SNES")))
        .collect()
}

#[test]
fn blue_batch_cancel_remains_clickable_at_1024_by_600() {
    let context = egui::Context::default();
    let mut app = blue_app(&context, games());
    app.router.current = Route::BrowsePlay;
    let selected = app.library.game(1).unwrap();
    app.batch_state
        .prepare_blue(vec![(selected.archive.clone(), None)])
        .unwrap();
    app.batch_open = true;
    let strings = shown(&context, &mut app, COMPACT);
    assert!(has(&strings, "Batch metadata enrichment"));
    assert!(has(&strings, "Start selected enrichment"));
    let output = frame(&context, &mut app, COMPACT);
    let cancel = text_bounds(&output, "Cancel batch");
    assert_eq!(cancel.len(), 1);
    assert!(
        egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(COMPACT[0], COMPACT[1]))
            .contains_rect(cancel[0])
    );
    click(&context, &mut app, COMPACT, cancel[0].center());
    assert!(
        !app.batch_state.active(),
        "Cancel batch at {:?} did not close the prepared session",
        cancel[0]
    );
}

#[test]
fn blue_batch_can_resume_after_window_closes_and_selection_clears() {
    let context = egui::Context::default();
    let mut app = blue_app(&context, games());
    app.router.current = Route::BrowsePlay;
    let selected = app.library.game(1).unwrap();
    app.batch_state
        .prepare_blue(vec![(selected.archive.clone(), None)])
        .unwrap();
    app.batch_open = false;
    app.batch_selection.clear();
    let output = frame(&context, &mut app, COMPACT);
    let resume = text_bounds(&output, "Resume batch");
    assert_eq!(resume.len(), 1);
    assert!(
        egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(COMPACT[0], COMPACT[1]))
            .contains_rect(resume[0])
    );
    click(&context, &mut app, COMPACT, resume[0].center());
    assert!(app.batch_open);
    assert!(app.batch_state.active());
}

#[test]
fn blue_home_shows_the_approved_first_screen_then_the_tasks_and_setup() {
    let context = egui::Context::default();
    let mut app = blue_app(&context, games());
    // The first screen needs no scrolling on a desktop.
    let strings = shown(&context, &mut app, DESKTOP);
    for wanted in [HERO_TITLE, OPEN_LIBRARY, EXPLORE_TOOLS, "Quick Actions"] {
        assert!(has(&strings, wanted), "{wanted}");
    }
    for (_, label) in ACTIONS {
        assert!(has(&strings, label), "{label}");
    }
    let strings = shown(&context, &mut app, WHOLE_PAGE);
    assert!(has(&strings, "What would you like to do?"));
    for tile in &HOME_TILES {
        assert!(has(&strings, tile.title), "{} tile", tile.title);
    }
    assert!(has(&strings, "Setup status"));
    assert!(has(&strings, "Recent activity"));
    // The Classic Home's own layout is not repeated.
    assert!(!has(&strings, "Things you can do"));
    assert!(!has(&strings, "Your game library"));
    // Nothing was played, so no game is shown as played.
    assert!(has(&strings, "Games you play will appear here."));
}

#[test]
fn home_figures_are_the_librarys_own_and_unknown_ones_are_not_zero() {
    let context = egui::Context::default();
    let mut games = games();
    games.push(archive(99, "Unsorted", None));
    let mut app = blue_app(&context, games);
    app.environment = None;
    app.problem_summary = None;
    let value = |app: &App, label: &str| {
        app.home_figures()
            .into_iter()
            .find(|figure| figure.label == label)
            .unwrap()
            .value
    };
    assert_eq!(value(&app, "Total Games"), "13");
    // "Unknown system" is not a system.
    assert_eq!(value(&app, "Systems"), "1");
    assert_eq!(value(&app, "Verified"), "0");
    assert_eq!(value(&app, "Emulators"), "…");
    assert_eq!(value(&app, "Problems"), "…");
    app.loaded = false;
    assert_eq!(value(&app, "Total Games"), "…");
}

#[test]
fn mr_wizzy_counts_the_games_with_no_system_and_offers_the_page_for_them() {
    let context = egui::Context::default();
    let mut app = blue_app(&context, vec![archive(1, "Unsorted", None)]);
    // Before the games were counted no number is said.
    let words = app.home_wizzy_line().unwrap().words;
    assert!(!words.contains("no system"), "{words}");
    let asked = |games: Vec<i64>| archivefs_core::dat::collection_counts::CollectionCounts {
        decisions: archivefs_core::dat::open_decisions::OpenDecisions {
            folders: vec![archivefs_core::dat::open_decisions::UnknownFolder {
                folder: "/fixture".into(),
                system: archivefs_core::dat::open_decisions::FolderSystem::Ask("Why.".into()),
                games,
                kinds: Default::default(),
            }],
            ..Default::default()
        },
        ..Default::default()
    };
    app.auto_identify.counts = Some(asked(vec![1, 2]));
    let words = app.home_wizzy_line().unwrap().words;
    assert!(
        words.starts_with("2 games in one folder have no system yet."),
        "{words}"
    );
    app.auto_identify.counts = Some(asked(vec![1]));
    let line = app.home_wizzy_line().unwrap();
    let (words, action) = (line.words, line.action);
    assert!(words.starts_with("One game has no system yet."), "{words}");
    assert_eq!(action.unwrap().1, Route::FolderSystems);
    let mut app = blue_app(&context, games());
    if let Some(line) = app.home_wizzy_line() {
        let words = line.words;
        assert!(!words.contains("no system"), "{words}");
    }
}

#[test]
fn home_hero_buttons_and_quick_actions_open_their_pages() {
    let mut wanted = vec![
        (OPEN_LIBRARY, Route::BrowsePlay),
        (EXPLORE_TOOLS, Route::Section(Section::Advanced)),
    ];
    for (id, label) in ACTIONS {
        let entry = crate::gui_v2::nav_groups::entry(id).expect("a sidebar entry");
        wanted.push((label, entry.route().expect("a working page")));
    }
    for (label, route) in wanted {
        let context = egui::Context::default();
        let mut app = blue_app(&context, games());
        frame(&context, &mut app, DESKTOP);
        let layout = frame(&context, &mut app, DESKTOP);
        // The sidebar repeats some labels; Home's own is the rightmost.
        let point = text_bounds(&layout, label)
            .into_iter()
            .max_by(|a, b| a.min.x.total_cmp(&b.min.x))
            .unwrap_or_else(|| panic!("{label}"))
            .center();
        click(&context, &mut app, DESKTOP, point);
        assert_eq!(app.router.current, route, "{label}");
    }
}

#[test]
fn a_game_opened_this_session_is_shown_as_opened_not_played() {
    let context = egui::Context::default();
    let mut app = blue_app(&context, games());
    app.imagery.note_opened(3);
    let strings = shown(&context, &mut app, DESKTOP);
    assert!(has(&strings, "Recently opened"));
    assert!(has(&strings, "Blue Fixture 03"));
    // The card names the game, then its system on the line below.
    let layout = frame(&context, &mut app, DESKTOP);
    let lowest = |text: &str| {
        text_bounds(&layout, text)
            .into_iter()
            .filter(|rect| rect.min.x > page_left(&context))
            .max_by(|a, b| a.min.y.total_cmp(&b.min.y))
            .unwrap_or_else(|| panic!("{text}"))
    };
    let (title, system) = (
        lowest("Blue Fixture 03"),
        lowest("Super Nintendo Entertainment System"),
    );
    assert!(system.min.y >= title.center().y, "{title:?} {system:?}");
    assert!(
        (system.min.x - title.min.x).abs() < 1.0,
        "{title:?} {system:?}"
    );
    // The sidebar has its own "Recently Played" row.
    let headings = text_bounds(&frame(&context, &mut app, DESKTOP), RECENTLY_PLAYED)
        .into_iter()
        .filter(|rect| rect.min.x > page_left(&context))
        .count();
    assert_eq!(headings, 0);
}

#[test]
fn an_empty_library_gets_the_first_run_welcome() {
    let context = egui::Context::default();
    let mut app = blue_app(&context, Vec::new());
    let strings = shown(&context, &mut app, DESKTOP);
    assert!(has(&strings, FIRST_RUN_TITLE));
    assert!(has(&strings, "Let's find your games"));
    assert!(has(&strings, "Add game folder"));
}

#[test]
fn the_notice_of_the_packages_opens_history_and_can_be_hidden() {
    let context = egui::Context::default();
    let mut app = blue_app(&context, games());
    app.go(Route::Section(Section::Home));
    app.packages_notice = Some(65);
    let strings = shown(&context, &mut app, WHOLE_PAGE);
    assert!(
        strings
            .iter()
            .any(|value| value.starts_with("65 PlayStation packages were put back"))
    );
    super::verify_games_entry::click_text(&context, &mut app, WHOLE_PAGE, "Hide");
    assert_eq!(app.packages_notice, None);
    assert_eq!(app.router.current, Route::Section(Section::Home));
    app.packages_notice = Some(65);
    super::verify_games_entry::click_text(&context, &mut app, WHOLE_PAGE, "Show in History");
    assert_eq!(app.packages_notice, None);
    assert_eq!(app.router.current, Route::Section(Section::History));
}

#[test]
fn home_tiles_only_navigate_to_their_existing_pages() {
    for tile in &HOME_TILES {
        let context = egui::Context::default();
        let mut app = blue_app(&context, games());
        let layout = {
            frame(&context, &mut app, WHOLE_PAGE);
            frame(&context, &mut app, WHOLE_PAGE)
        };
        let point = text_bounds(&layout, tile.title)
            .into_iter()
            .filter(|rect| rect.min.x > page_left(&context))
            .max_by(|a, b| a.min.y.total_cmp(&b.min.y))
            .unwrap_or_else(|| panic!("{} tile", tile.title))
            .center();
        click(&context, &mut app, WHOLE_PAGE, point);
        assert_eq!(
            app.router.current,
            Route::Section(tile.section),
            "{}",
            tile.title
        );
        assert!(
            app.activity
                .jobs
                .values()
                .all(|job| !job.title.to_lowercase().contains("launch")),
            "{} started a launch",
            tile.title
        );
    }
}

#[test]
fn compact_home_keeps_the_library_button_in_view() {
    let context = egui::Context::default();
    let mut app = blue_app(&context, games());
    let layout = {
        frame(&context, &mut app, COMPACT);
        frame(&context, &mut app, COMPACT)
    };
    // The primary action is visible without scrolling at 1024x600.
    let open = text_bounds(&layout, OPEN_LIBRARY);
    assert!(
        open.iter().any(|rect| rect.max.y <= COMPACT[1] - 36.0),
        "The Library button is below the fold: {open:?}"
    );
    // Setup status folds into one strip further down.
    let tall = shown(&context, &mut app, [COMPACT[0], 690.0 * 4.0]);
    assert!(has(&tall, "Setup status"));
}

#[test]
fn selecting_a_game_never_launches_and_play_is_the_only_way_to_the_check() {
    let context = egui::Context::default();
    let mut app = blue_app(&context, games());
    app.router.current = Route::BrowsePlay;
    let layout = {
        frame(&context, &mut app, DESKTOP);
        frame(&context, &mut app, DESKTOP)
    };
    let card = text_bounds(&layout, "Blue Fixture 01")
        .into_iter()
        .next()
        .expect("a game card")
        .center();
    click(&context, &mut app, DESKTOP, card);
    // Selected, not launched: the route is the selection and no launch job
    // exists (reading its cover is the only work, as in Classic).
    assert_eq!(app.router.current, Route::BrowsePlayGame(1));
    assert!(
        app.activity
            .jobs
            .values()
            .all(|job| !job.title.to_lowercase().contains("launch")),
        "selecting started a launch"
    );
    let strings = shown(&context, &mut app, DESKTOP);
    assert!(has(&strings, crate::gui_v2::browse_play::SELECT_VS_PLAY));
    // The selection is still settling: no game file has been read for it,
    // the card says so, and Play is held back.
    assert!(
        !evidence_for(&app, 1),
        "a fresh selection read the game file"
    );
    assert!(has(&strings, PLAY_WAITS_FOR_CHECKS));
    // Until the checks pass, Play does nothing when clicked.
    let layout = frame(&context, &mut app, DESKTOP);
    let play = text_bounds(&layout, "Play")
        .into_iter()
        .find(|rect| rect.min.x > DESKTOP[0] * 0.5)
        .expect("Play")
        .center();
    click(&context, &mut app, DESKTOP, play);
    assert_eq!(app.router.current, Route::BrowsePlayGame(1));
}

use crate::gui_v2::browse_play::SELECTION_SETTLE_SECS;
use crate::gui_v2::launch_readiness_summary::PLAY_WAITS_FOR_CHECKS;

fn frame_at(context: &egui::Context, app: &mut App, size: [f32; 2], time: f64) -> Vec<String> {
    let output = context.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(size[0], size[1]),
            )),
            time: Some(time),
            ..Default::default()
        },
        |context| app.show(context),
    );
    text(&output)
}

fn fixture_path(id: i64) -> std::path::PathBuf {
    format!("/fixture/Blue Fixture {id:02}.iso").into()
}

/// Whether the read-only readiness check has started for (or finished with)
/// game `id`'s file.
fn evidence_for(app: &App, id: i64) -> bool {
    app.native_workflows
        .as_ref()
        .is_some_and(|workflows| workflows.has_evidence_for(&fixture_path(id)))
}

#[test]
fn rapid_selection_reads_no_game_file_until_the_selection_settles() {
    let context = egui::Context::default();
    let mut app = blue_app(&context, games());
    let mut time = 10.0;
    for id in 1..=4 {
        app.router.current = Route::BrowsePlayGame(id);
        let strings = frame_at(&context, &mut app, DESKTOP, time);
        // The selected game, its cover slot and Play are drawn at once.
        assert!(has(&strings, &format!("Blue Fixture {id:02}")));
        assert!(has(&strings, "Play"));
        assert!(has(&strings, PLAY_WAITS_FOR_CHECKS));
        time += SELECTION_SETTLE_SECS / 3.0;
        frame_at(&context, &mut app, DESKTOP, time);
        for earlier in 1..=id {
            assert!(
                !evidence_for(&app, earlier),
                "game {earlier} was read while browsing quickly"
            );
        }
    }
    // Once the selection stays put, exactly that game's check starts.
    frame_at(&context, &mut app, DESKTOP, time + SELECTION_SETTLE_SECS);
    assert!(evidence_for(&app, 4));
    for earlier in 1..=3 {
        assert!(!evidence_for(&app, earlier));
    }
    assert!(
        app.activity
            .jobs
            .values()
            .all(|job| !job.title.to_lowercase().contains("launch")),
        "selecting started a launch"
    );
}

#[test]
fn a_late_result_for_the_previous_game_is_never_shown_for_the_new_one() {
    let context = egui::Context::default();
    let mut app = blue_app(&context, games());
    app.router.current = Route::BrowsePlayGame(1);
    frame_at(&context, &mut app, DESKTOP, 1.0);
    frame_at(&context, &mut app, DESKTOP, 2.0);
    assert!(evidence_for(&app, 1));
    // Game 1's answer (whatever it is) belongs to game 1 only.
    app.router.current = Route::BrowsePlayGame(2);
    let strings = frame_at(&context, &mut app, DESKTOP, 2.05);
    assert!(has(&strings, PLAY_WAITS_FOR_CHECKS), "{strings:?}");
    assert!(!evidence_for(&app, 2));
    frame_at(&context, &mut app, DESKTOP, 3.0);
    assert!(evidence_for(&app, 2));
    assert!(!evidence_for(&app, 1));
    // Back to game 1: its check runs again for the current file, not from a
    // remembered answer.
    app.router.current = Route::BrowsePlayGame(1);
    frame_at(&context, &mut app, DESKTOP, 3.05);
    assert!(!evidence_for(&app, 1));
}

/// A game file that never answers (a FIFO with no writer stands in for a hung
/// remote mount) must not freeze Blue, disable Play, or be retried each frame.
#[cfg(unix)]
#[test]
fn a_game_on_storage_that_never_answers_does_not_freeze_the_library_or_block_play() {
    let dir = tempfile::tempdir().unwrap();
    let hung = dir.path().join("Hung Disc.iso");
    let status = std::process::Command::new("mkfifo")
        .arg(&hung)
        .status()
        .expect("mkfifo");
    assert!(status.success());
    let mut game = archive(1, "Hung Disc", Some("PlayStation"));
    game.absolute_path = hung.clone();
    let context = egui::Context::default();
    let mut app = blue_app(
        &context,
        vec![game, archive(2, "Blue Fixture 02", Some("SNES"))],
    );
    app.router.current = Route::BrowsePlayGame(1);
    let started = std::time::Instant::now();
    let mut time = 1.0;
    let mut strings = Vec::new();
    for _ in 0..20 {
        strings = frame_at(&context, &mut app, DESKTOP, time);
        time += 0.1;
    }
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "Blue waited on the file: {:?}",
        started.elapsed()
    );
    let workflows = app.native_workflows.as_ref().unwrap();
    assert!(
        workflows.has_evidence_for(&hung),
        "one check for the hung file"
    );
    let generation = workflows
        .app
        .selected_evidence_ui
        .selected_evidence_generation;
    // Still pending: Play is on screen and does nothing when clicked.
    assert!(has(&strings, "Play"));
    let pending = matches!(
        workflows.app.selected_evidence_ui.selected_evidence,
        crate::selected_evidence_page::SelectedEvidenceState::Loading { .. }
    );
    assert!(pending, "the hung file's check should still be waiting");
    assert!(has(&strings, PLAY_WAITS_FOR_CHECKS), "{strings:?}");
    let layout = frame(&context, &mut app, DESKTOP);
    let play = text_bounds(&layout, "Play")
        .into_iter()
        .find(|rect| rect.min.x > DESKTOP[0] * 0.5)
        .expect("Play")
        .center();
    click(&context, &mut app, DESKTOP, play);
    assert_eq!(app.router.current, Route::BrowsePlayGame(1));
    app.router.current = Route::BrowsePlayGame(1);
    // The clicks above advanced egui's own clock.
    time += 1.0;
    // Further frames never start another check for the same file.
    for _ in 0..10 {
        frame_at(&context, &mut app, DESKTOP, time);
        time += 0.1;
    }
    let workflows = app.native_workflows.as_ref().unwrap();
    assert_eq!(
        workflows
            .app
            .selected_evidence_ui
            .selected_evidence_generation,
        generation,
        "the hung file was checked again"
    );
    // Choosing another game stops waiting on the hung one straight away.
    app.router.current = Route::BrowsePlayGame(2);
    frame_at(&context, &mut app, DESKTOP, time);
    assert!(
        !app.native_workflows
            .as_ref()
            .unwrap()
            .has_evidence_for(&hung)
    );
    // Release the parked worker thread.
    let _ = std::fs::OpenOptions::new().write(true).open(&hung);
}

#[test]
fn compact_library_keeps_readiness_and_play_above_the_fold_before_and_after_the_check() {
    let context = egui::Context::default();
    let mut app = blue_app(&context, games());
    app.router.current = Route::BrowsePlayGame(1);
    for time in [1.0, 1.05, 3.0, 3.05, 4.0] {
        frame_at(&context, &mut app, COMPACT, time);
        let layout = context.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(COMPACT[0], COMPACT[1]),
                )),
                time: Some(time + 0.01),
                ..Default::default()
            },
            |context| app.show(context),
        );
        let play = text_bounds(&layout, "Play");
        assert!(
            play.iter().any(|rect| rect.max.y <= COMPACT[1]),
            "Play is below the fold at {time}: {play:?}"
        );
        let details = text_bounds(&layout, "Game details");
        assert!(
            details.iter().any(|rect| rect.max.y <= COMPACT[1]),
            "Game details is below the fold at {time}: {details:?}"
        );
    }
    // Let the read-only check for the (missing) fixture file finish, as the
    // app's own frame loop would.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let workflows = app.native_workflows.as_mut().unwrap();
        workflows.poll(&context, &mut app.activity);
        let loading = matches!(
            workflows.app.selected_evidence_ui.selected_evidence,
            crate::selected_evidence_page::SelectedEvidenceState::Loading { .. }
        );
        if !loading || std::time::Instant::now() > deadline {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    frame_at(&context, &mut app, COMPACT, 6.0);
    let layout = context.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(COMPACT[0], COMPACT[1]),
            )),
            time: Some(6.01),
            ..Default::default()
        },
        |context| app.show(context),
    );
    let strings = text(&layout);
    // The card now names the check's real answer, never the old promise.
    assert!(
        !strings
            .iter()
            .any(|s| s.contains("Play will show what is missing"))
    );
    assert!(!has(&strings, "! Checking"), "{strings:?}");
    let play = text_bounds(&layout, "Play");
    assert!(
        play.iter().any(|rect| rect.max.y <= COMPACT[1]),
        "Play is below the fold after the check: {play:?} {strings:?}"
    );
}

#[test]
fn browse_play_shows_no_developer_placeholder_filters() {
    let context = egui::Context::default();
    let mut app = blue_app(&context, games());
    app.router.current = Route::BrowsePlay;
    let strings = shown(&context, &mut app, DESKTOP);
    // Unimplemented readiness filters are not advertised to players.
    assert!(!strings.iter().any(|s| s.contains("Proposed")));
    assert!(!strings.iter().any(|s| s.contains("does not keep yet")));
    // The four readiness views are all offered.
    for label in ["All", "Ready", "Needs attention", "Launch not checked"] {
        assert!(has(&strings, label), "{label} missing: {strings:?}");
    }
    // Needs attention is still a working filter.
    let layout = frame(&context, &mut app, DESKTOP);
    let attention = text_bounds(&layout, "Needs attention")
        .into_iter()
        .next()
        .expect("Needs attention")
        .center();
    click(&context, &mut app, DESKTOP, attention);
    assert_eq!(app.filter.readiness, ReadinessFilter::NeedsAttention);
    // Launch not checked is selectable from the same row and Ready fits beside it.
    let layout = frame(&context, &mut app, DESKTOP);
    let not_checked = text_bounds(&layout, "Launch not checked")
        .into_iter()
        .next()
        .expect("Launch not checked")
        .center();
    click(&context, &mut app, DESKTOP, not_checked);
    assert_eq!(app.filter.readiness, ReadinessFilter::NotChecked);
}

#[test]
fn browse_play_readiness_control_fits_the_compact_window() {
    let context = egui::Context::default();
    let mut app = blue_app(&context, games());
    app.router.current = Route::BrowsePlay;
    // Narrow: one dropdown showing the current view, inside the window.
    let narrow = [620.0, 480.0];
    let layout = frame(&context, &mut app, narrow);
    let rects = text_bounds(&layout, "All");
    assert!(
        rects.iter().any(|r| r.min.x >= 0.0 && r.max.x <= narrow[0]),
        "readiness control outside the window: {rects:?}"
    );
    assert!(
        text_bounds(&layout, "Not checked").is_empty()
            && text_bounds(&layout, "Launch not checked").is_empty(),
        "dropdown is closed"
    );
    // Compact desktop and wide: all four choices side by side in the window,
    // the last with its short name.
    let layout = frame(&context, &mut app, COMPACT);
    for label in ["All", "Ready", "Needs attention", "Not checked"] {
        let rects = text_bounds(&layout, label);
        assert!(
            rects
                .iter()
                .any(|r| r.min.x >= 0.0 && r.max.x <= COMPACT[0]),
            "{label} outside the window: {rects:?}"
        );
    }
}

/// At 150% scale (1600x900 pixels is 1067x600 points) the Library's filter
/// chips and the view buttons do not run over one another, and Rescan, Add
/// and Identify stay reachable (visible, or in the Quick actions menu).
#[test]
fn library_header_and_filter_row_fit_at_150_percent_scale() {
    let context = egui::Context::default();
    let mut app = blue_app(&context, games());
    app.simple.set_ui_scale(1.5);
    app.router.current = Route::BrowsePlay;
    let size = [1600.0 / 1.5, 900.0 / 1.5];
    frame(&context, &mut app, size);
    let layout = frame(&context, &mut app, size);
    let labels = [
        "All",
        "Ready",
        "Needs attention",
        "Not checked",
        "Big Picture",
    ];
    let mut spans: Vec<(&str, egui::Rect)> = Vec::new();
    for label in labels {
        let rects = text_bounds(&layout, label);
        // A narrow window folds the four readiness choices into one
        // dropdown, so a chip may legitimately not be drawn.
        let Some(rect) = rects.iter().find(|r| r.min.y > 60.0 && r.min.y < 260.0) else {
            assert!(
                !["All", "Big Picture"].contains(&label),
                "{label} is not drawn: {rects:?}"
            );
            continue;
        };
        assert!(
            rect.min.x >= 0.0 && rect.max.x <= size[0],
            "{label}: {rect:?}"
        );
        spans.push((label, *rect));
    }
    // Rows of one line: no two labels on the same row overlap.
    for (i, (a, ra)) in spans.iter().enumerate() {
        for (b, rb) in &spans[i + 1..] {
            let same_row = (ra.center().y - rb.center().y).abs() < ra.height();
            assert!(
                !(same_row && ra.intersects(*rb)),
                "{a} and {b} overlap: {ra:?} {rb:?}"
            );
        }
    }
    // The three actions are reachable: drawn, or inside Quick actions.
    let strings = text(&layout);
    assert!(
        (has(&strings, "Search for Games") && has(&strings, "Add New Folder"))
            || has(&strings, "Quick actions"),
        "no way to rescan or add folders: {strings:?}"
    );
}

#[test]
fn browse_play_shows_a_sort_control_that_reorders_the_list() {
    use crate::gui_v2::library::SortOrder;
    let context = egui::Context::default();
    let mut rows = games();
    // Only game 3 has a known size larger than the rest; game 7 has none.
    rows[2].size_bytes = Some(900);
    rows[6].size_bytes = None;
    let mut app = blue_app(&context, rows);
    app.router.current = Route::BrowsePlay;
    // The Sort control sits under the compact layout's filters panel.
    app.browse_play.filters_open = true;
    let strings = shown(&context, &mut app, COMPACT);
    assert!(has(&strings, "Sort: Title A–Z"), "{strings:?}");
    let ids = |app: &mut App| -> Vec<i64> {
        let indices = app.browse_play_indices();
        indices
            .iter()
            .map(|index| app.library.games[*index].archive.id)
            .collect()
    };
    assert_eq!(ids(&mut app), (1..=12).collect::<Vec<_>>());
    app.filter.sort = SortOrder::LargestFirst;
    let strings = shown(&context, &mut app, COMPACT);
    assert!(has(&strings, "Sort: Size, largest"));
    assert!(has(
        &strings,
        "1 of 12 games has no size; it is listed after the rest, by title."
    ));
    let order = ids(&mut app);
    assert_eq!(order.first(), Some(&3));
    assert_eq!(order.last(), Some(&7));
    // Equal sizes keep title order.
    assert_eq!(order[1..11], [1, 2, 4, 5, 6, 8, 9, 10, 11, 12]);
}

#[test]
fn the_classic_home_is_unchanged() {
    let context = egui::Context::default();
    let mut app = blue_app(&context, games());
    app.simple = crate::gui_v2::simple_shell::ShellState::classic_view();
    let strings = shown(&context, &mut app, DESKTOP);
    assert!(has(&strings, "Your game library"));
    assert!(!has(&strings, HERO_TITLE));
}

// ---- Batch 4: Game Details ----

fn with_saved_record(
    games: Vec<PersistedArchive>,
    id: i64,
    values: archivefs_core::screenscraper_enrichment::AcceptedScreenScraperMetadata,
) -> Library {
    let mut library = Library::new(games);
    let index = library
        .games
        .iter()
        .position(|game| game.archive.id == id)
        .unwrap();
    library.games[index].screenscraper = Some(
        archivefs_core::screenscraper_enrichment::PersistedScreenScraperEnrichment {
            archive_id: id,
            values,
            receipt: archivefs_core::screenscraper_enrichment::ScreenScraperEnrichmentReceipt {
                undo: None,
                provider: "ScreenScraper".into(),
                provider_record_id: "ss-7".into(),
                retrieved_at_unix_seconds: 1,
                match_basis: "verified hash".into(),
                before: Default::default(),
                accepted: Default::default(),
                media_reference_count: 0,
                field_sources: Default::default(),
            },
        },
    );
    library
}

#[test]
fn game_information_rows_show_only_saved_values() {
    use crate::gui_v2::game_detail_blue::information_rows;
    let library = with_saved_record(
        games(),
        2,
        archivefs_core::screenscraper_enrichment::AcceptedScreenScraperMetadata {
            developer: Some("Fixture Developer".into()),
            release_year: Some(1994),
            genre: Some("   ".into()),
            languages: Some(vec!["en".into(), "fr".into()]),
            ..Default::default()
        },
    );
    let rows = information_rows(library.game(2).unwrap());
    assert_eq!(
        rows,
        vec![
            ("Developer", "Fixture Developer".to_string()),
            ("Year", "1994".to_string()),
            ("Languages", "en, fr".to_string()),
        ]
    );
    // No saved record: no rows, never guessed ones.
    assert!(information_rows(library.game(1).unwrap()).is_empty());
}

#[test]
fn blue_readiness_keeps_red_for_real_failures_only() {
    use crate::gui_v2::launch_readiness_summary::ReadinessPresentationState as State;
    use crate::gui_v2::launch_readiness_summary::blue_status_tone;
    use crate::ui::components::StatusTone;
    for setup in [
        State::NeedsEmulator,
        State::NeedsFirmware,
        State::NeedsIdentityReview,
    ] {
        assert_eq!(blue_status_tone(setup), StatusTone::Warning, "{setup:?}");
    }
    for failure in [
        State::SourceUnavailable,
        State::MediaUnreadable,
        State::Blocked,
    ] {
        assert_eq!(
            blue_status_tone(failure),
            StatusTone::Blocked,
            "{failure:?}"
        );
    }
    assert_eq!(blue_status_tone(State::Ready), StatusTone::Success);
}

#[test]
fn blue_game_details_put_readiness_information_and_advanced_beside_the_hero() {
    let context = egui::Context::default();
    let mut app = blue_app(&context, games());
    app.router.current = Route::Game(2);
    frame(&context, &mut app, DESKTOP);
    let first = frame(&context, &mut app, DESKTOP);
    for wanted in ["Can I play it?", "More for this game", "Blue Fixture 02"] {
        assert!(
            visible_text(&first, wanted),
            "{wanted} missing: {:?}",
            text(&first)
        );
    }
    let readiness = text_bounds(&first, "Can I play it?")[0];
    let hero = text_bounds(&first, "More for this game")[0];
    assert!(
        readiness.min.x > hero.max.x,
        "readiness must be beside the hero: {readiness:?} {hero:?}"
    );
    // The readiness card now includes firmware and save-state guidance. The
    // following cards may be below the fold, but must stay in the right column
    // and be reachable in the original viewport.
    for label in ["Game information", "Advanced details"] {
        let output = scroll_to_text(&context, &mut app, DESKTOP, label);
        let card = text_bounds(&output, label)[0];
        assert!(
            card.min.x >= readiness.min.x,
            "{label} left the right column: {card:?} {readiness:?}"
        );
    }
    // Opening a game never starts a launch.
    assert!(
        app.activity
            .jobs
            .values()
            .all(|job| !job.title.to_lowercase().contains("launch"))
    );
    // The Classic page keeps its single column without the new cards.
    app.simple.enabled = false;
    let output = scroll_to_text(&context, &mut app, DESKTOP, "More for this game");
    assert!(!has(&text(&output), "Can I play it?"));
}

#[test]
fn arcade_game_details_explain_missing_machine_and_controller_evidence_at_compact_size() {
    let context = egui::Context::default();
    let mut arcade_game = archive(41, "Pac-Man", Some("Arcade"));
    arcade_game.archive_kind = "arcade_set_directory".into();
    let mut app = blue_app(&context, vec![arcade_game]);
    app.router.current = Route::Game(41);
    shown(&context, &mut app, COMPACT);
    let output = page_reachability::scroll_to_text(
        &context,
        &mut app,
        COMPACT,
        "Connected controller mapping and compatibility: Unknown.",
    );
    let strings = text(&output);
    for expected in [
        "Arcade controls",
        "A single verified MAME machine identity is not available for this game.",
        "Original controls are unknown until machine identity is established.",
        "Connected controller mapping and compatibility: Unknown.",
    ] {
        assert!(has(&strings, expected), "{expected} missing: {strings:?}");
    }
    assert!(!has(&strings, "controller works"));
}

// ---- Batch 5: Setup & Doctor ----

pub(super) fn snapshot_with_sources() -> crate::gui_v2::environment::EnvironmentSnapshot {
    crate::gui_v2::environment::EnvironmentSnapshot {
        config_present: true,
        database_present: true,
        source_count: 1,
        available_sources: 1,
        ..Default::default()
    }
}

#[test]
fn setup_steps_say_the_same_thing_in_both_views_and_next_step_prefers_attention() {
    use crate::gui_v2::onboarding::{StepState, next_step, setup_steps};
    let library = Library::new(games());
    let snapshot = snapshot_with_sources();
    let steps = setup_steps(&snapshot, &library);
    assert_eq!(steps.len(), 5);
    assert_eq!(steps[0].label, "Folder available");
    // Games but no emulator: emulators need attention and lead.
    assert_eq!(steps[1].state, StepState::Attention);
    let (index, step) = next_step(&steps).unwrap();
    assert_eq!(index, 1);
    assert_eq!(step.action.unwrap().0, "Open Emulator Setup");
    // Nothing needing attention: the first optional step with an action.
    let empty = Library::new(Vec::new());
    let steps = setup_steps(&snapshot, &empty);
    assert_eq!(next_step(&steps).unwrap().0, 1);
}

/// Setup says what the game folders are NOW, from the background storage
/// check, not the reading taken when EmuWiz started ("1 available"): a drive
/// that went away, a folder that is gone and a folder that cannot be read are
/// each said in the same words as Home and the Library toolbar.
#[test]
fn setup_says_what_each_game_folder_is_now_not_what_it_was_at_the_start() {
    use crate::gui_v2::onboarding::{StepState, setup_steps};
    use archivefs_core::catalogue_health::{FolderFinding, FolderState};
    let snapshot = snapshot_with_sources();
    let mut library = Library::new(games());
    let folder = std::path::Path::new(&library.games[0].archive.absolute_path)
        .parent()
        .unwrap()
        .to_path_buf();
    let detail = |library: &Library| setup_steps(&snapshot, library)[0].detail.clone();
    assert_eq!(detail(&library), "1 configured · 1 answering");
    for (state, said) in [
        (FolderState::Away, "1 configured · 1 not connected"),
        (FolderState::FolderGone, "1 configured · 1 folder missing"),
        (FolderState::NoPermission, "1 configured · 1 no permission"),
        (FolderState::NotResponding, "1 configured · 1 not answering"),
    ] {
        library.set_storage(&[FolderFinding {
            folder: folder.clone(),
            state,
        }]);
        assert_eq!(detail(&library), said);
        let step = &setup_steps(&snapshot, &library)[0];
        assert_eq!(step.state, StepState::Attention);
        assert!(!step.detail.contains("available"), "no stale reading");
    }
    library.set_storage(&[]);
    assert_eq!(detail(&library), "1 configured · 1 answering");
    library.mark_checks_pending();
    assert_eq!(detail(&library), "1 configured · checking…");
}

/// A game whose folder is not there now carries a short mark in the shared
/// folder-state words, read from the state already stored with it: none while
/// the check runs or when the game is there.
#[test]
fn a_game_whose_folder_is_not_there_carries_the_folder_state_mark() {
    use archivefs_core::catalogue_health::{FolderFinding, FolderState};
    let mut library = Library::new(games());
    let folder = std::path::Path::new(&library.games[0].archive.absolute_path)
        .parent()
        .unwrap()
        .to_path_buf();
    assert_eq!(library.games[0].drive_mark(), None);
    for (state, said) in [
        (FolderState::Away, "not connected"),
        (FolderState::NotResponding, "not answering"),
        (FolderState::FolderGone, "folder missing"),
        (FolderState::NoPermission, "no permission"),
    ] {
        library.set_storage(&[FolderFinding {
            folder: folder.clone(),
            state,
        }]);
        assert_eq!(library.games[0].drive_mark(), Some(said), "{state:?}");
    }
    library.set_storage(&[]);
    assert_eq!(library.games[0].drive_mark(), None);
}

#[test]
fn blue_setup_shows_step_cards_and_the_next_step_while_classic_keeps_its_grid() {
    let context = egui::Context::default();
    let mut app = blue_app(&context, games());
    app.environment = Some(snapshot_with_sources());
    app.router.current = Route::Section(Section::Setup);
    let strings = shown(&context, &mut app, DESKTOP);
    assert!(has(&strings, "1. Games folder"));
    assert!(has(&strings, "NEXT STEP"));
    assert!(!has(&strings, "System setup"));
    // Switch the way Settings does, so the remembered Classic style returns.
    app.simple.enabled = false;
    let strings = shown(&context, &mut app, DESKTOP);
    // Classic keeps its own System setup card and grid.
    assert!(has(&strings, "System setup"));
    assert!(!has(&strings, "NEXT STEP"));
}

#[test]
fn creating_a_starter_config_asks_first_and_cancel_or_escape_change_nothing() {
    use crate::gui_v2::onboarding::SetupConfirm;
    let target = std::path::PathBuf::from("/nonexistent-emuwiz-test/config.toml");
    let context = egui::Context::default();
    let mut app = blue_app(&context, games());
    app.environment = Some(crate::gui_v2::environment::EnvironmentSnapshot {
        starter_config_path: Some(target.clone()),
        ..snapshot_with_sources()
    });
    app.router.current = Route::Section(Section::Setup);
    // A tall window: the Configuration card sits mid-page.
    const DESKTOP: [f32; 2] = [1672.0, 2400.0];
    frame(&context, &mut app, DESKTOP);
    let layout = frame(&context, &mut app, DESKTOP);
    let request = text_bounds(&layout, "Create Starter Config…")
        .into_iter()
        .next()
        .expect("the create button")
        .center();
    click(&context, &mut app, DESKTOP, request);
    // Asked, not done: the dialog names the exact file; no job started.
    assert_eq!(
        app.setup_actions.confirm,
        Some(SetupConfirm::StarterConfig(target.clone()))
    );
    assert!(app.setup_actions.job.is_none());
    let strings = shown(&context, &mut app, DESKTOP);
    assert!(
        strings
            .iter()
            .any(|value| value.contains("/nonexistent-emuwiz-test/config.toml"))
    );
    // Cancel is focused first and closes it without a job.
    let layout = frame(&context, &mut app, DESKTOP);
    let cancel = text_bounds(&layout, "Cancel")
        .into_iter()
        .next()
        .expect("Cancel")
        .center();
    click(&context, &mut app, DESKTOP, cancel);
    assert!(app.setup_actions.confirm.is_none());
    assert!(app.setup_actions.job.is_none());
    assert!(!target.exists());
    // Escape closes it too.
    app.setup_actions.confirm = Some(SetupConfirm::StarterConfig(target.clone()));
    frame(&context, &mut app, DESKTOP);
    let _ = context.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(DESKTOP[0], DESKTOP[1]),
            )),
            events: vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        },
        |context| app.show(context),
    );
    assert!(app.setup_actions.confirm.is_none());
    assert!(app.setup_actions.job.is_none());
}

#[test]
fn a_stale_confirmation_creates_nothing() {
    // The person confirmed a path that is not the current configuration
    // location: refused before anything is written.
    let directory = tempfile::tempdir().unwrap();
    let stale = directory.path().join("elsewhere").join("config.toml");
    let error = crate::gui_v2::backend::create_starter_config_at(&stale).unwrap_err();
    assert!(error.contains("Nothing was created"), "{error}");
    assert!(!stale.exists());
    assert!(!stale.parent().unwrap().exists());
}

// ---- Batch 9: Saves ----

#[test]
fn saves_opens_native_save_vault_without_starting_a_restore() {
    use crate::gui_v2::legacy::overlay_for;
    // The explicit specialist handoff remains available; the native action
    // below must stay inside Blue instead of invoking it.
    assert_eq!(
        overlay_for(Section::Saves),
        Some(crate::navigation::ToolsOverlay::SaveVault)
    );
    // No other handoff silently opens the vault.
    for section in crate::gui_v2::routes::SECTIONS {
        if *section != Section::Saves {
            assert_eq!(overlay_for(*section), None, "{section:?}");
        }
    }
    let context = egui::Context::default();
    let mut app = blue_app(&context, games());
    app.saves_states.inventory = Some(saves_inventory(Vec::new()));
    app.router.current = Route::Section(Section::Saves);
    let strings = shown(&context, &mut app, DESKTOP);
    assert!(has(&strings, "PS2 Save Vault"));
    assert!(
        strings
            .iter()
            .any(|value| value.contains("Read-only inspection"))
    );
    assert!(!app.saves_states.vault_open);
    assert!(app.native_workflows.is_none());
    assert!(!has(&strings, "Replace existing save"));

    let strings = text(&click_label(&context, &mut app, DESKTOP, "PS2 Save Vault"));
    assert!(app.saves_states.vault_open);
    assert_eq!(app.router.current, Route::Section(Section::Saves));
    assert!(has(&strings, "Check PCSX2 Cards"));
    assert!(
        strings
            .iter()
            .any(|value| value.contains("Explicit confirmation required"))
    );
    assert!(has(&strings, "Back to save inventory"));
    assert!(!has(&strings, "Replace existing save"));
    assert!(!has(&strings, "Legacy / Advanced interface"));
    assert!(app.handoff_status.is_none());
    assert_eq!(app.activity.running(), 0);
    let native = app.native_workflows.as_ref().unwrap();
    assert!(matches!(
        native.app.emulator_readiness.pcsx2_status,
        crate::pcsx2_page::Pcsx2StatusState::Idle
    ));
    assert!(
        native
            .app
            .emulator_readiness
            .pcsx2_save_vault
            .manual_loading
            .is_none()
    );
}

#[test]
fn readiness_views_never_suggest_the_whole_library_was_assessed() {
    use crate::gui_v2::library::CheckedReadiness;
    let context = egui::Context::default();
    let mut app = blue_app(&context, games());
    app.router.current = Route::BrowsePlay;
    let first = app.library.games[0].clone();
    app.browse_play
        .record_readiness(&first, Some(CheckedReadiness::NotReady("Needs emulator")));
    let total = app.library.games.len();
    for view in [
        ReadinessFilter::Ready,
        ReadinessFilter::NeedsAttention,
        ReadinessFilter::NotChecked,
    ] {
        app.filter.readiness = view;
        app.filter.cache_aware = true;
        let strings = shown(&context, &mut app, DESKTOP);
        let note = format!("1 of {total} games launch-checked so far");
        assert!(
            strings.iter().any(|s| s.contains(&note)),
            "{view:?} lacks the progress note: {strings:?}"
        );
    }
    // Not checked is described as "no result yet", never as a failure.
    app.filter.readiness = ReadinessFilter::NotChecked;
    let strings = shown(&context, &mut app, DESKTOP);
    assert!(
        strings
            .iter()
            .any(|s| s.contains("only means no result yet, not a problem"))
    );
    assert!(!strings.iter().any(|s| s.contains("Not ready")));
    // A finished negative result is named, with its reason, in Needs attention.
    app.filter.readiness = ReadinessFilter::NeedsAttention;
    let strings = shown(&context, &mut app, DESKTOP);
    assert!(
        strings
            .iter()
            .any(|s| s.contains("Not ready · Needs emulator")),
        "{strings:?}"
    );
}

/// The owner's TV case: 1080p at 150% is a 1280x720-point window. The Library's
/// first row of covers must be on screen without scrolling, with the less used
/// controls under one closed panel that opens on a click.
#[test]
fn the_first_row_of_covers_is_on_screen_at_1080p_and_150_percent() {
    const TV: [f32; 2] = [1280.0, 720.0];
    let context = egui::Context::default();
    let mut app = blue_app(&context, games());
    app.router.current = Route::BrowsePlay;
    frame(&context, &mut app, TV);
    let layout = frame(&context, &mut app, TV);
    let strings = text(&layout);
    assert!(
        has(&strings, "▶ Collections, systems and view"),
        "{strings:?}"
    );
    assert!(!has(&strings, "One per Game"), "the panel starts closed");
    // A whole first row: the title of a card in it ends above the status bar.
    let card = text_bounds(&layout, "Blue Fixture 01");
    let bottom = card
        .iter()
        .map(|rect| rect.max.y)
        .fold(f32::INFINITY, f32::min);
    assert!(
        bottom < TV[1] - 56.0,
        "the first card is not fully on screen: {card:?}"
    );
    // The closed panel opens from its header and shows the View choices.
    let header = text_bounds(&layout, "▶ Collections, systems and view");
    click(&context, &mut app, TV, header[0].center());
    let opened = shown(&context, &mut app, TV);
    assert!(
        has(&opened, "Super Nintendo Entertainment System"),
        "{opened:?}"
    );
    assert!(app.browse_play.filters_open);
}

/// "Check again" on a game's readiness card also asks for the library to be
/// read again, so a game renamed or moved is looked for at its path in the
/// database and not the stale one shown.
#[test]
fn check_again_reads_the_library_again() {
    use crate::gui_v2::launch_readiness_summary::ReadinessAction;
    let context = egui::Context::default();
    let mut app = blue_app(&context, games());
    app.router.current = Route::BrowsePlayGame(1);
    frame(&context, &mut app, DESKTOP);
    frame(&context, &mut app, DESKTOP);
    assert!(app.load_job.is_none(), "no load running before");
    let workflows = app.native_workflows.as_mut().expect("workflows exist");
    let _ = workflows.readiness_action_route(&context, ReadinessAction::RecheckReadiness, 1);
    // The request is pending until the app takes it and starts the reload;
    // the disconnected test backend ends that job at once, so the proof is
    // that the app consumed the request.
    assert!(
        workflows.take_library_reload(),
        "Check again must ask for a library reload"
    );
    let workflows = app.native_workflows.as_mut().expect("workflows exist");
    let _ = workflows.readiness_action_route(&context, ReadinessAction::RecheckReadiness, 1);
    frame(&context, &mut app, DESKTOP);
    assert!(
        !app.native_workflows
            .as_mut()
            .expect("workflows exist")
            .take_library_reload(),
        "the app must take the request and start the reload"
    );
}

#[test]
fn mr_wizzy_greets_plainly_and_never_claims_more_than_he_knows() {
    use crate::gui_v2::home_blue::front::friendly_greeting;
    assert!(friendly_greeting(0).contains("Add a folder"));
    assert!(friendly_greeting(1).contains("1 game."));
    assert!(friendly_greeting(2_000).contains("2,000 games"));
    assert!(!friendly_greeting(5).contains("verified"));
}

#[test]
fn mr_wizzy_does_not_claim_an_empty_library_while_it_is_still_loading() {
    let context = egui::Context::default();
    let mut app = blue_app(&context, Vec::new());
    app.loaded = false;
    let line = app.home_wizzy_line().unwrap();
    assert!(
        line.words.starts_with("Loading your games"),
        "{}",
        line.words
    );
    assert!(line.action.is_none());
}

/// The app's own path: storage findings arrive after the start through
/// `set_storage`. A drive that is really away gets the note on Home. A folder
/// that is merely gone (the drive is there, the folder is not) is a different
/// fault ("Game folder not found") and gets no "waiting for a drive" note,
/// though the toolbar still counts it among the games it cannot reach.
#[test]
fn storage_findings_after_the_start_give_the_drive_note_only_for_a_drive_that_is_away() {
    use archivefs_core::catalogue_health::{FolderFinding, FolderState};
    let context = egui::Context::default();
    let mut app = blue_app(&context, games());
    app.environment = None;
    app.problem_summary = None;
    let folder = std::path::Path::new(&app.library.games[0].archive.absolute_path)
        .parent()
        .unwrap()
        .to_path_buf();
    let total_note = |app: &App| {
        app.home_figures()
            .into_iter()
            .find(|figure| figure.label == "Total Games")
            .unwrap()
            .note
    };
    assert_eq!(total_note(&app), None);
    Arc::make_mut(&mut app.library).set_storage(&[FolderFinding {
        folder: folder.clone(),
        state: FolderState::FolderGone,
    }]);
    assert!(
        app.library.unavailable.values().sum::<usize>() > 0,
        "the toolbar counts a gone folder as unreachable"
    );
    assert_eq!(total_note(&app), None, "a gone folder is not a drive away");
    Arc::make_mut(&mut app.library).set_storage(&[FolderFinding {
        folder,
        state: FolderState::Away,
    }]);
    assert!(
        total_note(&app).is_some_and(|text| text.contains("waiting for a drive")),
        "a drive that is away is said on Home, as the toolbar says it"
    );
}

/// A drive that is there but does not answer, or cannot be checked: Home says
/// so in its own words (never "waiting for a drive", which would claim it is
/// unplugged) and keeps every number as it is.
fn drive_note_after_storage_finding(
    state: archivefs_core::catalogue_health::FolderState,
) -> (Option<String>, Option<String>, String) {
    use archivefs_core::catalogue_health::FolderFinding;
    let context = egui::Context::default();
    let mut app = blue_app(&context, games());
    app.environment = None;
    app.problem_summary = None;
    let folder = std::path::Path::new(&app.library.games[0].archive.absolute_path)
        .parent()
        .unwrap()
        .to_path_buf();
    Arc::make_mut(&mut app.library).set_storage(&[FolderFinding { folder, state }]);
    let figure = |label: &str| {
        app.home_figures()
            .into_iter()
            .find(|figure| figure.label == label)
            .unwrap()
    };
    (
        figure("Total Games").note,
        figure("Verified").note,
        figure("Total Games").value,
    )
}

#[test]
fn a_drive_that_is_not_answering_is_said_on_home_without_claiming_it_is_unplugged() {
    let (total_note, verified_note, total) = drive_note_after_storage_finding(
        archivefs_core::catalogue_health::FolderState::NotResponding,
    );
    let said = total_note.expect("the Total tile explains it");
    assert!(said.contains("on a drive that isn't answering"), "{said}");
    assert!(!said.contains("waiting for a drive"), "{said}");
    assert!(verified_note.is_some_and(|text| text.contains("isn't answering")));
    assert_ne!(total, "0", "the number is not changed");
}

#[test]
fn a_drive_that_cannot_be_checked_is_said_on_home_in_the_careful_words() {
    let (total_note, _, total) =
        drive_note_after_storage_finding(archivefs_core::catalogue_health::FolderState::Uncertain);
    let said = total_note.expect("the Total tile explains it");
    assert!(said.contains("on a drive that isn't answering"), "{said}");
    assert!(!said.contains("waiting for a drive"), "{said}");
    assert_ne!(total, "0");
}

/// Games on a drive that is not connected: the tiles say so instead of a bare
/// 0 or an unexplained total; nothing away is as before; while storage is
/// still being looked at nothing is claimed.
#[test]
fn home_tiles_explain_games_on_a_drive_that_is_not_connected() {
    use archivefs_core::catalogue_health::FolderState;
    let context = egui::Context::default();
    let mut app = blue_app(&context, games());
    app.environment = None;
    app.problem_summary = None;
    let tile = |app: &App, label: &str| {
        let figure = app
            .home_figures()
            .into_iter()
            .find(|figure| figure.label == label)
            .unwrap();
        (figure.value, figure.note)
    };
    // Nothing away: as today.
    assert_eq!(tile(&app, "Verified"), ("0".to_string(), None));
    assert_eq!(tile(&app, "Total Games").1, None);
    // Every drive away but nothing ever matched: the 0 is true, so it stays,
    // with the note (no claim that something is waiting to be proven).
    {
        let library = Arc::make_mut(&mut app.library);
        for game in &mut library.games {
            game.storage = Some(FolderState::Away);
        }
        library.recount_away();
    }
    let (value, note) = tile(&app, "Verified");
    assert_eq!(value, "0");
    assert!(note.is_some_and(|text| text.contains("waiting for a drive")));
    // Checked and found no match: never verified, so still the true 0.
    {
        let library = Arc::make_mut(&mut app.library);
        for game in &mut library.games {
            game.dat_state = Some(archivefs_core::LibraryDatState::NoMatch);
        }
        library.recount_away();
    }
    let (value, note) = tile(&app, "Verified");
    assert_eq!(value, "0");
    assert!(note.is_some_and(|text| text.contains("waiting for a drive")));
    // Every drive away and the games had saved matches: "Waiting", not 0.
    {
        let library = Arc::make_mut(&mut app.library);
        for game in &mut library.games {
            game.dat_state = Some(archivefs_core::LibraryDatState::Verified);
        }
        library.recount_away();
    }
    let (value, note) = tile(&app, "Verified");
    assert_eq!(value, "Waiting");
    assert!(note.is_some_and(|text| text.contains("for your drive")));
    assert!(
        tile(&app, "Total Games")
            .1
            .is_some_and(|text| text.contains("waiting for a drive"))
    );
    // One of two away, with a real verified figure: the figure stays, the
    // sub-line explains a drop.
    {
        let library = Arc::make_mut(&mut app.library);
        let away = library.games.len() - 1;
        for game in library.games.iter_mut().take(away) {
            game.storage = None;
        }
        library.verification.verified = 5;
        library.recount_away();
    }
    let (value, note) = tile(&app, "Verified");
    assert_eq!(value, "5");
    assert_eq!(note.as_deref(), Some("1 waiting for a drive"));
    // Still looking after the start: neither "0" nor "Waiting".
    Arc::make_mut(&mut app.library).mark_checks_pending();
    let (value, note) = tile(&app, "Verified");
    assert_eq!(value, "Checking…");
    assert_eq!(note, None);
    assert_eq!(tile(&app, "Total Games").1, None);
}
