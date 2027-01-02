//! The game the person opened follows them into the tools that work on a
//! game's saves, cheats and options, so it is never picked twice.
use super::verify_games_entry::click_text;
use super::*;
use crate::gui_v2::routes::ToolPage;

fn app_with_games(context: &egui::Context) -> App {
    let mut app = fixture(context);
    app.simple.enabled = true;
    app.library = Arc::new(Library::new(
        (1..=3)
            .map(|id| archive(id, &format!("Context Fixture {id}"), Some("SNES")))
            .collect(),
    ));
    app.loaded = true;
    app
}

#[test]
fn opening_a_game_then_a_save_tool_shows_that_game() {
    let context = egui::Context::default();
    let mut app = app_with_games(&context);
    app.go(Route::BrowsePlayGame(2));
    assert_eq!(app.active_game, Some(2));
    app.go(Route::Tool(ToolPage::SaveManager));
    assert_eq!(app.active_game, Some(2), "a game-less page keeps the game");
    let strings = text(&frame(&context, &mut app, [1400.0, 900.0]));
    assert!(strings.iter().any(|s| s == "Working on:"), "{strings:?}");
    assert!(strings.iter().any(|s| s == "Context Fixture 2"));
}

#[test]
fn not_this_game_drops_the_context() {
    let context = egui::Context::default();
    let mut app = app_with_games(&context);
    app.go(Route::Game(1));
    app.go(Route::Tool(ToolPage::CheatExtras));
    app.active_game = None;
    let strings = text(&frame(&context, &mut app, [1400.0, 900.0]));
    assert!(!strings.iter().any(|s| s == "Working on:"));
}

#[test]
fn a_game_that_left_the_library_is_forgotten() {
    let context = egui::Context::default();
    let mut app = app_with_games(&context);
    app.active_game = Some(99);
    app.go(Route::Tool(ToolPage::SaveEditor));
    let strings = text(&frame(&context, &mut app, [1400.0, 900.0]));
    assert!(!strings.iter().any(|s| s == "Working on:"));
    assert_eq!(app.active_game, None);
}

#[test]
fn going_back_to_a_game_makes_it_the_one_being_worked_on() {
    let context = egui::Context::default();
    let mut app = app_with_games(&context);
    app.go(Route::BrowsePlayGame(1));
    app.go(Route::Tool(ToolPage::SaveManager));
    app.go(Route::BrowsePlayGame(2));
    assert_eq!(app.active_game, Some(2));
    app.back();
    app.back();
    assert_eq!(app.active_game, Some(1));
}

#[test]
fn a_new_game_replaces_the_saves_search_it_filled_but_not_the_persons_own() {
    use crate::gui_v2::save_manager::State;
    let mut state = State::default();
    state.start_on_game(1, "First");
    state.start_on_game(2, "Second");
    assert_eq!(state.search_text(), "Second");
    state.type_search("my own words");
    state.start_on_game(3, "Third");
    assert_eq!(state.search_text(), "my own words");
}

#[test]
fn the_all_saves_page_offers_to_narrow_to_the_game_being_worked_on() {
    let context = egui::Context::default();
    let mut app = app_with_games(&context);
    app.go(Route::BrowsePlayGame(3));
    // The list of every save; `SavesStates` is the overview of shortcuts.
    app.go(Route::Section(Section::Saves));
    let strings = text(&frame(&context, &mut app, [1400.0, 900.0]));
    assert!(strings.iter().any(|s| s == "Working on:"), "{strings:?}");
    assert!(strings.iter().any(|s| s == "Show only this game's saves"));
    // Pressing it lands on that game's saves page, not a handoff, and the
    // per-game page is already about that game: no second strip.
    click_text(
        &context,
        &mut app,
        [1400.0, 900.0],
        "Show only this game's saves",
    );
    assert_eq!(
        app.router.current,
        Route::Task {
            section: Section::Saves,
            game: 3,
        }
    );
    let strings = text(&frame(&context, &mut app, [1400.0, 900.0]));
    assert!(!strings.iter().any(|s| s == "Show only this game's saves"));
}

#[test]
fn a_picked_games_page_holds_its_version_enhancements_and_cheats_together() {
    use crate::gui_v2::routes::Section;
    let context = egui::Context::default();
    let mut app = app_with_games(&context);
    app.library = Arc::new(Library::new(vec![archive(
        7,
        "Context Fixture (Europe) (Rev 1)",
        Some("NES"),
    )]));
    // Left on another list by an earlier visit: the picked game opens on
    // the one view all the same.
    app.mods.open_cheats();
    app.open_changes_for(7);
    assert!(app.mods.on_game_view());
    let strings = text(&frame(&context, &mut app, [1400.0, 4000.0]));
    for wanted in [
        "Your version of the game",
        "Check this game now",
        "Graphics and enhancements",
        "EmuWiz has no widescreen or frame-rate switch for this system's emulators yet.",
        "Cheats and trainers",
        "Installed mods",
        "Add a patch or a mod",
    ] {
        assert!(strings.iter().any(|s| s == wanted), "{wanted}: {strings:?}");
    }
    // The older way in, which asks again what to work on, is not needed here.
    assert!(!strings.iter().any(|s| s == "Choose what to work on"));
    // "Find a cheat" leads to the cheats, not back to this same view.
    app.mods.open_cheats();
    app.go(Route::Task {
        section: Section::Mods,
        game: 7,
    });
    assert!(!app.mods.on_game_view());
}

#[test]
fn a_ps3_game_is_led_to_rpcs3s_own_patches_and_picking_a_game_opens_its_changes() {
    let context = egui::Context::default();
    let mut app = app_with_games(&context);
    app.library = Arc::new(Library::new(vec![archive(
        7,
        "Context Fixture (Europe)",
        Some("PS3"),
    )]));
    app.go(Route::Tool(ToolPage::ModsPatches));
    let size = [1400.0, 4000.0];
    // Opened first, as a person does: the first look forgets what was typed.
    let _ = frame(&context, &mut app, size);
    app.tools.mods_patches.type_for_test("context");
    let label = text(&frame(&context, &mut app, size))
        .into_iter()
        .find(|s| s.starts_with("Context Fixture") && s.contains('·'))
        .expect("the game is offered");
    let _ = click_label(&context, &mut app, size, &label);
    let strings = text(&frame(&context, &mut app, size));
    assert!(
        strings.iter().any(|s| s == "Your version of the game"),
        "{strings:?}"
    );
    assert!(
        !strings.iter().any(|s| s.contains("no widescreen")),
        "RPCS3's patches are just that"
    );
    let _ = click_label(&context, &mut app, size, "Show RPCS3 patches");
    assert!(app.mods.activation_open());
}
