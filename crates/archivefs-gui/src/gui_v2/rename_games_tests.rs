use eframe::egui;

use super::*;
use crate::gui_v2::nav_groups;
use crate::gui_v2::routes::breadcrumb_labels;

fn frame(
    ctx: &egui::Context,
    state: &RomOrganisationPageState,
    page: &mut RenameGamesUi,
    events: Vec<egui::Event>,
) -> (egui::FullOutput, Option<RenameAction>) {
    let mut action = None;
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1200.0, 1100.0),
        )),
        events,
        ..Default::default()
    };
    let platforms = vec![("SNES".to_string(), "3".to_string())];
    let output = ctx.run(input, |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            action = show_rename_games(
                ui,
                state,
                page,
                &PageInput {
                    mascot: None,
                    folded: false,
                    busy: false,
                    platforms: &platforms,
                },
            );
        });
    });
    (output, action)
}

fn shows(output: &egui::FullOutput, needle: &str) -> bool {
    fn find(shape: &egui::Shape, needle: &str) -> bool {
        match shape {
            egui::Shape::Text(text) => text.galley.text().contains(needle),
            egui::Shape::Vec(nested) => nested.iter().any(|s| find(s, needle)),
            _ => false,
        }
    }
    output.shapes.iter().any(|c| find(&c.shape, needle))
}

/// The page is the one Rename Games page: header, scope, and no second
/// preview or Apply of its own (those are the one card's).
#[test]
fn rename_games_page_has_one_scope_card_and_no_second_apply() {
    let ctx = egui::Context::default();
    let state = RomOrganisationPageState::default();
    let mut page = RenameGamesUi::default();
    let (output, action) = frame(&ctx, &state, &mut page, Vec::new());
    assert!(shows(&output, "Rename Games"));
    assert!(shows(&output, "Choose games or a platform"));
    assert!(
        !shows(&output, "Verified:"),
        "the old second preview is gone"
    );
    assert!(!shows(&output, "Apply"));
    assert!(action.is_none());
}

/// The chosen platform is named as people know it, not by its stored id.
#[test]
fn the_chosen_platform_is_named_as_on_every_other_page() {
    let ctx = egui::Context::default();
    let state = RomOrganisationPageState::default();
    let mut page = RenameGamesUi {
        platform_choice: "AmstradGX4000".into(),
        ..Default::default()
    };
    let (output, _) = frame(&ctx, &state, &mut page, Vec::new());
    assert!(shows(&output, "Amstrad GX4000"));
    assert!(!shows(&output, "AmstradGX4000"));
}

#[test]
fn rename_games_nav_entry_resolves_to_the_new_page() {
    let entry = nav_groups::ENTRIES
        .iter()
        .find(|entry| entry.id == "rename-games")
        .expect("the sidebar has Rename Games");
    assert_eq!(entry.route(), Some(Route::RenameGames));
    assert_eq!(
        nav_groups::entry_for(&Route::RenameGames).unwrap().id,
        "rename-games"
    );
}

#[test]
fn rename_games_breadcrumb_is_exactly_rename_games() {
    assert_eq!(
        breadcrumb_labels(&Route::RenameGames, None),
        ["Your Collection", "Rename Games"]
    );
}

#[test]
fn rename_games_library_context_actions_set_scope_and_route_to_the_page() {
    let ctx = egui::Context::default();
    let mut app = crate::gui_v2::tests::fixture(&ctx);
    app.library = std::sync::Arc::new(crate::gui_v2::library::Library::new(vec![
        crate::gui_v2::tests::archive(1, "Alpha", Some("SNES")),
        crate::gui_v2::tests::archive(2, "Beta", Some("SNES")),
    ]));
    app.rename_from_game(2);
    assert_eq!(app.router.current, Route::RenameGames);
    assert!(app.rename_games.auto_preview);
    match app.canonical_organisation.scope() {
        Some(OrganisationScope::Games { games, .. }) => {
            assert_eq!(games.len(), 1);
            assert_eq!(games[0].archive_id, 2);
        }
        other => panic!("expected a one-game scope, got {other:?}"),
    }
    app.go(Route::BrowsePlay);
    app.rename_from_platform("SNES");
    assert_eq!(app.router.current, Route::RenameGames);
    match app.canonical_organisation.scope() {
        Some(OrganisationScope::Platforms { names, games }) => {
            assert!(names.contains("SNES"));
            assert_eq!(games.len(), 2);
        }
        other => panic!("expected a platform scope, got {other:?}"),
    }
}

#[test]
fn use_the_whole_library_scopes_every_game_of_every_system() {
    let ctx = egui::Context::default();
    let mut app = crate::gui_v2::tests::fixture(&ctx);
    app.library = std::sync::Arc::new(crate::gui_v2::library::Library::new(vec![
        crate::gui_v2::tests::archive(1, "Alpha", Some("SNES")),
        crate::gui_v2::tests::archive(2, "Beta", Some("NES")),
        crate::gui_v2::tests::archive(3, "Gamma", Some("Mega Drive")),
    ]));
    app.rename_games_act(RenameAction::ChooseWholeLibrary);
    match app.canonical_organisation.scope() {
        Some(OrganisationScope::Platforms { names, games }) => {
            assert_eq!(names.len(), 3, "every system");
            assert_eq!(games.len(), 3, "every game");
        }
        other => panic!("expected a whole-library scope, got {other:?}"),
    }
}
