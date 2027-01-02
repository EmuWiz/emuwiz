//! The Library's "Verify Games" entry point and Game Details' per-game
//! Verify / Re-check action. Navigation only: both open the existing read-only
//! verification pages, which own catalogue choice, Preview and confirmation.
//! Nothing here reads a game file, a catalogue or the real library.
use super::*;
use crate::gui_v2::browse_play::VERIFY_GAMES;
use crate::gui_v2::game_dat_check::{self, MISSING_CATALOGUE_HELP, Stage, Target};

const DESKTOP: [f32; 2] = [1672.0, 941.0];

fn blue_app(context: &egui::Context, games: Vec<PersistedArchive>) -> App {
    let mut app = fixture(context);
    app.simple.enabled = true;
    app.library = Arc::new(Library::new(games));
    app.loaded = true;
    app
}

fn games() -> Vec<PersistedArchive> {
    vec![
        archive(1, "Alpha", Some("SNES")),
        archive(2, "Bravo", Some("SNES")),
        archive(3, "Charlie", Some("Mega Drive")),
    ]
}

/// The status bar along the bottom of the window, with room to spare.
const STATUS_BAR_CLEARANCE: f32 = 64.0;

pub(super) fn click_text(context: &egui::Context, app: &mut App, size: [f32; 2], label: &str) {
    context.style_mut(|style| style.animation_time = 0.0);
    frame(context, app, size);
    let layout = frame(context, app, size);
    let point = text_bounds(&layout, label)
        .into_iter()
        // Below the title bar and above the status bar: a control under the
        // status bar is painted but its click lands on the bar ("View Activity").
        .find(|rect| rect.min.y > 64.0 && rect.max.y < size[1] - STATUS_BAR_CLEARANCE)
        .unwrap_or_else(|| {
            panic!(
                "{label} is not clearly on screen at {size:?} (under the status bar or off the page): {:?} in {:?}",
                text_bounds(&layout, label),
                text(&layout)
            )
        })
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
}

fn shown(context: &egui::Context, app: &mut App, size: [f32; 2]) -> Vec<String> {
    frame(context, app, size);
    text(&frame(context, app, size))
}

#[test]
fn library_verify_games_keeps_the_chosen_system() {
    let context = egui::Context::default();
    let mut app = blue_app(&context, games());
    app.router.current = Route::BrowsePlay;
    app.filter.select_platform("SNES".into());
    // Verify Games is in the Library's Quick actions menu.
    click_text(&context, &mut app, DESKTOP, "Quick actions");
    click_text(&context, &mut app, DESKTOP, VERIFY_GAMES);
    assert_eq!(app.router.current, Route::Section(Section::Check));
    assert_eq!(app.check_platform.as_deref(), Some("SNES"));
    let strings = shown(&context, &mut app, DESKTOP);
    assert!(
        strings
            .iter()
            .any(|line| line == "Super Nintendo Entertainment System games"),
        "{strings:?}"
    );
    // The collection is not counted yet: the page says so and gives no
    // number of identified games.
    assert!(
        strings
            .iter()
            .any(|line| line == "Checking\u{2026} 2 games here."),
        "{strings:?}"
    );
    assert!(
        !strings
            .iter()
            .any(|line| line.contains("content-verified,")
                || line.ends_with("games content-verified.")),
        "{strings:?}"
    );
    assert!(
        app.verification_job.is_none() && app.verification.is_none(),
        "opening Check Games starts nothing"
    );
}

#[test]
fn library_verify_games_without_a_system_opens_the_platform_choice() {
    let context = egui::Context::default();
    let mut app = blue_app(&context, games());
    app.router.current = Route::BrowsePlay;
    // A system chosen earlier on Check Games must not leak into "All systems".
    app.check_platform = Some("Mega Drive".into());
    // Verify Games is in the Library's Quick actions menu.
    click_text(&context, &mut app, DESKTOP, "Quick actions");
    click_text(&context, &mut app, DESKTOP, VERIFY_GAMES);
    assert_eq!(app.router.current, Route::Section(Section::Check));
    assert_eq!(app.check_platform, None);
    let strings = shown(&context, &mut app, DESKTOP);
    assert!(
        strings.iter().any(|line| line == "Identify Games"),
        "{strings:?}"
    );
    // The system's own card, with its Identify button; no system is open.
    assert!(
        strings
            .iter()
            .any(|line| line == "Super Nintendo Entertainment System"),
        "{strings:?}"
    );
    assert!(
        strings.iter().any(|line| line == "Identify these games"),
        "{strings:?}"
    );
    assert!(app.verification_job.is_none());
}

#[test]
fn game_details_verify_this_game_opens_the_one_game_check() {
    let context = egui::Context::default();
    let mut app = blue_app(&context, games());
    app.router.current = Route::Game(1);
    panel_pending(&mut app, 1);
    // Already bound to this game, so the check page reads no real catalogue
    // inventory, configuration or database when it is painted.
    let game = app.library.game(1).unwrap().clone();
    app.game_dat_check.target = Some(Target::of(&game));
    // Tall enough that the button clears the status bar (the page text is larger).
    click_text(&context, &mut app, [1280.0, 1400.0], "Verify this game");
    assert_eq!(app.router.current, Route::GameCheck(1));
}

#[test]
fn a_saved_result_is_offered_as_a_re_check_and_never_shown_as_verified() {
    use super::super::game_verification_guidance::Action;
    let mut no_match = Library::new(games()).game(1).unwrap().clone();
    no_match.dat_state = Some(archivefs_core::LibraryDatState::NoMatch);
    assert_eq!(Action::one_game_check(&no_match, None), Action::Recheck);
    assert_eq!(
        Action::one_game_check(&no_match, None).label(),
        "Re-check this game"
    );
    assert_eq!(
        Action::one_game_check(&no_match, None).route(&no_match),
        Route::GameCheck(1)
    );
    let unchecked = Library::new(games()).game(2).unwrap().clone();
    assert_eq!(
        Action::one_game_check(&unchecked, None).label(),
        "Verify this game"
    );
}

#[test]
fn a_game_without_a_known_system_goes_to_check_games_first() {
    use super::super::game_verification_guidance::Action;
    let library = Library::new(vec![archive(9, "Mystery", None)]);
    let game = library.game(9).unwrap();
    assert_eq!(
        Action::one_game_check(game, None).route(game),
        Route::Section(Section::Check)
    );
    // Clicked from Game Details, it opens the system list, not a system
    // chosen earlier on Check Games.
    let context = egui::Context::default();
    let mut app = blue_app(&context, vec![archive(9, "Mystery", None)]);
    app.check_platform = Some("SNES".into());
    app.router.current = Route::Game(9);
    panel_pending(&mut app, 9);
    // Tall enough that the button clears the status bar (the page text is larger).
    click_text(&context, &mut app, [1280.0, 1400.0], "Verify this game");
    assert_eq!(app.router.current, Route::Section(Section::Check));
    assert_eq!(app.check_platform, None);
    assert!(app.verification_job.is_none());
}

#[test]
fn an_invalidated_proof_or_re_check_guidance_is_offered_as_a_re_check() {
    use super::super::game_verification_guidance::{Action, Guidance};
    let mut invalidated = Library::new(games()).game(1).unwrap().clone();
    invalidated.dat_proof_invalidated = true;
    assert_eq!(Action::one_game_check(&invalidated, None), Action::Recheck);
    let unchecked = Library::new(games()).game(2).unwrap().clone();
    let recheck = Guidance {
        reason: "Audit has no usable exact result",
        explanation: String::new(),
        action: Action::Recheck,
        checked: None,
    };
    assert_eq!(
        Action::one_game_check(&unchecked, Some(&recheck)),
        Action::Recheck
    );
}

#[test]
#[allow(clippy::field_reassign_with_default)] // the state's other fields are private to its module
fn a_missing_catalogue_is_explained_and_links_dat_management() {
    let library = Library::new(games());
    let game = library.game(1).unwrap();
    let mut state = game_dat_check::State::default();
    state.target = Some(Target::of(game));
    state.stage = Stage::Choose;
    let mut action = None;
    let painted = crate::shared_apply_warnings::test_support::render(|ui| {
        action = game_dat_check::show(ui, &mut state, 1);
    });
    for wanted in [
        "No ready catalogue covers Super Nintendo Entertainment System. Set one up first; nothing has been checked.",
        MISSING_CATALOGUE_HELP,
        "Set up verification",
        "Choose a catalogue for Super Nintendo Entertainment System",
        game_dat_check::NOT_NEEDED_TO_PLAY,
    ] {
        assert!(painted.contains(wanted), "{wanted}: {painted}");
    }
    assert!(!painted.contains("Verified"), "{painted}");
    assert!(action.is_none());
}

#[test]
fn the_game_page_scrolls_so_verify_this_game_clears_the_status_bar() {
    // At 1280x1200 the button first sits under the bottom status bar. The page
    // must scroll so that, at the end, every control is clear of the bar and
    // can be clicked: nothing may stay unreachable beneath it.
    use super::page_reachability::wheel_gesture;
    let context = egui::Context::default();
    context.style_mut(|style| style.animation_time = 0.0);
    let size = [1280.0, 1200.0];
    let mut app = blue_app(&context, vec![archive(9, "Mystery", None)]);
    app.router.current = Route::Game(9);
    panel_pending(&mut app, 9);
    frame(&context, &mut app, size);
    wheel_gesture(&context, &mut app, size, 10000.0); // to the top
    // Scroll down a step at a time, as a person does, and note where the
    // button sits whenever it is on screen.
    let mut lowest_clear: Option<f32> = None;
    let mut seen = false;
    for _ in 0..60 {
        let layout = frame(&context, &mut app, size);
        if let Some(rect) = text_bounds(&layout, "Verify this game")
            .into_iter()
            .find(|rect| rect.min.y > 64.0)
        {
            seen = true;
            if rect.max.y < size[1] - STATUS_BAR_CLEARANCE {
                lowest_clear = Some(rect.max.y);
                break;
            }
        }
        wheel_gesture(&context, &mut app, size, -120.0);
    }
    assert!(seen, "Verify this game never appeared on the Game page");
    assert!(
        lowest_clear.is_some(),
        "no scroll position brings Verify this game clear of the status bar"
    );
}

/// With automatic identification off, one press of "Identify these games"
/// starts the check and stays on the page; it used to lead to another page
/// that wanted a preview and a confirmation first.
#[test]
fn identify_these_games_checks_them_where_it_is_pressed() {
    use super::super::auto_identify::SystemCheck;
    let context = egui::Context::default();
    let mut app = blue_app(&context, games());
    app.auto_identify.enabled = false;
    app.check_platform("SNES".into());
    app.verification = None;
    click_text(
        &context,
        &mut app,
        DESKTOP,
        super::super::identify_games_page::IDENTIFY,
    );
    assert_eq!(app.router.current, Route::Section(Section::Check));
    assert!(matches!(
        app.auto_identify.system_check("SNES"),
        Some(SystemCheck::Waiting(_) | SystemCheck::Running { .. })
    ));
    assert_eq!(app.auto_identify.system_check("NES"), None);
    assert!(!app.auto_identify.enabled, "the setting is not touched");
    // While it is under way there is a Stop, and no second Identify.
    let strings = shown(&context, &mut app, DESKTOP);
    assert!(strings.iter().any(|line| line == "Stop"), "{strings:?}");
    assert!(
        !strings
            .iter()
            .any(|line| line == super::super::identify_games_page::IDENTIFY)
    );
    // It runs before the first count has ended: the page says why there are
    // no numbers yet.
    let follow = super::super::identify_games_page::NUMBERS_FOLLOW;
    assert!(!strings.iter().any(|line| line == follow), "{strings:?}");
    app.auto_identify.begin_system();
    app.auto_identify.start_with(|cancel, _, _| {
        while !cancel.load(std::sync::atomic::Ordering::Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        Ok(Default::default())
    });
    let strings = shown(&context, &mut app, DESKTOP);
    assert!(strings.iter().any(|line| line == follow), "{strings:?}");
    // With numbers on the page, it says that they are older than the check.
    let before = super::super::identify_games_page::NUMBERS_BEFORE;
    assert!(!strings.iter().any(|line| line == before), "{strings:?}");
    app.auto_identify.counts = Some(Default::default());
    let strings = shown(&context, &mut app, DESKTOP);
    app.auto_identify.stop_system_check();
    assert!(strings.iter().any(|line| line == before), "{strings:?}");
    assert!(!strings.iter().any(|line| line == follow), "{strings:?}");
}
