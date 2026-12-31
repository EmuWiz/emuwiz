use eframe::egui;

use super::*;
use crate::gui_v2::nav_groups;
use crate::gui_v2::routes::breadcrumb_labels;

fn frame(
    ctx: &egui::Context,
    state: &RomOrganisationPageState,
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
    let (output, action) = frame(&ctx, &state, Vec::new());
    assert!(shows(&output, "Rename Games"));
    assert!(shows(&output, "Choose games or a platform"));
    assert!(
        !shows(&output, "Verified:"),
        "the old second preview is gone"
    );
    assert!(!shows(&output, "Apply"));
    assert!(action.is_none());
}

fn platforms(names: &[&str]) -> OrganisationScope {
    OrganisationScope::Platforms {
        names: names.iter().map(|name| name.to_string()).collect(),
        games: Vec::new(),
    }
}

/// The closed list says what is chosen now, however it was chosen, and never
/// a platform picked earlier.
#[test]
fn the_platform_list_says_what_is_chosen_now() {
    let listed: Vec<(String, String)> = ["GameBoy", "NES", "SNES"]
        .iter()
        .map(|name| (name.to_string(), "1".to_string()))
        .collect();
    let games = OrganisationScope::Games {
        games: Vec::new(),
        hidden_by_filter: 0,
    };
    let folders = OrganisationScope::Folders(Vec::new());
    let whole = platforms(&["GameBoy", "NES", "SNES"]);
    let one = platforms(&["SNES"]);
    for (scope, words, picked) in [
        (None, "Choose a platform", None),
        (Some(&one), display_name_for("SNES"), Some("SNES")),
        (Some(&platforms(&["GameBoy", "NES"])), "2 platforms", None),
        (Some(&whole), "The whole library", None),
        (Some(&games), "Games you picked", None),
        (Some(&folders), "Folders you picked", None),
    ] {
        assert_eq!(chosen_words(scope, &listed), words);
        assert_eq!(one_platform(scope).as_deref(), picked, "{words}");
    }
    // On the page: one platform, then the whole library after it.
    let ctx = egui::Context::default();
    let mut state = RomOrganisationPageState::default();
    state.set_scope(Some(one));
    let (output, action) = frame(&ctx, &state, Vec::new());
    assert!(shows(&output, display_name_for("SNES")));
    assert!(action.is_none(), "showing it chooses nothing");
    state.set_scope(Some(games));
    let (output, action) = frame(&ctx, &state, Vec::new());
    assert!(shows(&output, "Games you picked"));
    assert!(!shows(&output, display_name_for("SNES")));
    assert!(action.is_none());
}

/// The chosen platform is named as people know it, not by its stored id.
#[test]
fn the_chosen_platform_is_named_as_on_every_other_page() {
    let ctx = egui::Context::default();
    let mut state = RomOrganisationPageState::default();
    state.set_scope(Some(platforms(&["AmstradGX4000"])));
    let (output, _) = frame(&ctx, &state, Vec::new());
    assert!(shows(&output, "Amstrad GX4000"));
    assert!(!shows(&output, "AmstradGX4000"));
}

/// No two systems EmuWiz knows are shown alike. A library can still hold one
/// under a name that is not its stored one: then both rows say which is which.
#[test]
fn no_two_platforms_in_the_list_read_the_same() {
    let list = |names: &[&str]| -> Vec<(String, String)> {
        let row = |name: &&str| (name.to_string(), "1".to_string());
        names.iter().map(row).collect()
    };
    let shown = |platforms: &[(String, String)]| -> Vec<String> {
        let name = |(name, _): &(String, String)| listed_name(name, platforms);
        platforms.iter().map(name).collect()
    };
    let known = list(&archivefs_core::canonical_platform_names());
    for (name, (id, _)) in shown(&known).iter().zip(&known) {
        assert_eq!(name, display_name_for(id), "nothing is added");
    }
    let twice = list(&["Enterprise", "Enterprise 64/128", "SNES"]);
    assert_eq!(
        shown(&twice),
        [
            "Enterprise 64/128 \u{b7} Enterprise",
            "Enterprise 64/128 \u{b7} Enterprise 64/128",
            "Super Nintendo Entertainment System",
        ]
    );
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

#[test]
fn the_page_says_before_any_choice_which_files_keep_their_names() {
    assert!(KEEP_NAMES_NOTE.contains("7z and RAR"));
    assert!(KEEP_NAMES_NOTE.contains("collection archives"));
    assert!(KEEP_NAMES_NOTE.contains("library title"));
}

#[test]
fn the_page_has_no_second_button_for_taking_a_platform_or_checking() {
    let source = include_str!("rename_games.rs");
    let page_code = source.split("#[cfg(test)]").next().unwrap();
    assert!(!page_code.contains("\"Use this platform\""));
    assert!(!page_code.contains("primary_button(ui, \"Check names\")"));
}
