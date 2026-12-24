//! The first cards remembered from the last complete list: shown at once on
//! the next start of exactly the same library, never as verified or
//! available, and handed over to the real first rows without a jump.
use super::*;
use crate::gui_v2::dat_exact_tests::{audit_and_save, fixture as dat_fixture, load_library, names};
use crate::gui_v2::start_page::{self, Remembered};

fn remember(db: &std::path::Path, ids: Vec<i64>, total: usize) {
    let database = archivefs_core::Database::open_read_only(db).unwrap();
    start_page::write(&Remembered {
        stamp: start_page::stamp(db, &database).expect("a stamp for the fixture"),
        view: start_page::view_of(&Filter::default(), false, false).unwrap(),
        total,
        ids,
        systems: None,
    })
    .unwrap();
}

#[test]
fn a_remembered_page_is_used_only_for_the_library_it_was_written_for() {
    let _scope = archivefs_core::test_environment::isolate_test_data();
    let temp = dat_fixture(&names(5));
    audit_and_save(&temp);
    let whole = load_library(&temp.db).unwrap();
    let ids: Vec<i64> = whole.games.iter().take(3).map(|g| g.archive.id).collect();
    remember(&temp.db, ids.clone(), whole.games.len());

    let page = start_page::for_start(&temp.db).expect("the same library");
    let shown: Vec<i64> = (page.indices.iter())
        .map(|&i| page.library.games[i].archive.id)
        .collect();
    assert_eq!(shown, ids, "the same cards in the same order");
    assert_eq!(page.total, Some(whole.games.len()));
    for game in &page.library.games {
        assert!(
            game.checks_pending && game.dat_exact.is_none(),
            "never verified"
        );
        assert_eq!(
            game.not_here(),
            Some(crate::gui_v2::library::CHECKING_STORAGE)
        );
        assert_ne!(game.identity_summary(), "Verified");
    }

    // Any change to a listed row: not used.
    let connection = rusqlite::Connection::open(&temp.db).unwrap();
    connection
        .execute(
            "UPDATE archives SET display_name = display_name || ' (renamed)' WHERE id = ?1",
            [ids[1]],
        )
        .unwrap();
    drop(connection);
    assert!(
        start_page::for_start(&temp.db).is_none(),
        "the library changed"
    );

    // A view a start does not open with is never remembered.
    let searched = Filter {
        search: "zelda".into(),
        ..Filter::default()
    };
    assert!(start_page::view_of(&searched, false, false).is_none());
    assert!(start_page::view_of(&Filter::default(), true, false).is_none());
    assert!(start_page::view_of(&Filter::default(), false, true).is_none());
}

#[test]
fn remembered_cards_show_at_once_on_the_shelf_only_and_hand_over_to_the_first_rows() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let temp = dat_fixture(&names(5));
    audit_and_save(&temp);
    let whole = load_library(&temp.db).unwrap();
    let ids: Vec<i64> = whole.games.iter().take(3).map(|g| g.archive.id).collect();
    remember(&temp.db, ids.clone(), whole.games.len());
    let page = start_page::for_start(&temp.db).unwrap();

    app.loaded = false;
    app.library = Arc::new(Library::default());
    let (sender, receiver) = std::sync::mpsc::channel();
    app.backend.rx = receiver;
    let id = app.activity.queue_with(
        "Loading library",
        Route::BrowsePlay,
        activity::CancelPolicy::SafeNow,
    );
    app.load_job = Some(id);
    sender
        .send(crate::gui_v2::backend::Event::StartPage {
            id,
            page: Box::new(page),
        })
        .unwrap();
    app.poll(&context);
    assert!(app.browse_play.start_page.is_some());
    assert!(
        app.library.games.is_empty(),
        "no other screen sees the cards"
    );

    app.router.current = Route::BrowsePlay;
    frame(&context, &mut app, [1400.0, 900.0]);
    let output = frame(&context, &mut app, [1400.0, 900.0]);
    let strings = text(&output);
    assert!(
        strings
            .iter()
            .any(|s| s == crate::gui_v2::browse_play::START_PAGE_NOTE)
    );
    // On one line, so it is never taller than the letters that replace it.
    assert_eq!(note_rows(&output), Some(1), "the note never wraps");
    frame(&context, &mut app, [800.0, 900.0]);
    let narrow = frame(&context, &mut app, [800.0, 900.0]);
    assert_eq!(note_rows(&narrow), Some(1), "nor in a narrow window");
    frame(&context, &mut app, [1400.0, 900.0]);
    assert!(
        strings
            .iter()
            .any(|s| s == &format!("{} games", whole.games.len())),
        "the remembered total, not the cards drawn"
    );
    assert!(!strings.iter().any(|s| s == "Verified"));

    // Details of a remembered card wait for the list.
    app.router.current = Route::Game(ids[0]);
    let strings = text(&frame(&context, &mut app, [1400.0, 900.0]));
    assert!(
        !strings
            .iter()
            .any(|s| s.starts_with("This game is not in the current game list"))
    );

    // The real first rows: the cards are dropped, the same games stay in
    // the same order until the filter answers.
    let (first, _rest) = crate::gui_v2::backend::library_first_rows(&temp.db).unwrap();
    sender
        .send(crate::gui_v2::backend::Event::FirstRows {
            id,
            library: Arc::new(first),
        })
        .unwrap();
    app.poll(&context);
    assert!(app.browse_play.start_page.is_none());
    assert!(app.loaded);
    let kept: Vec<i64> = (app.browse_play.indices.iter())
        .map(|&i| app.library.games[i].archive.id)
        .collect();
    assert_eq!(kept, ids);
    assert_eq!(app.router.current, Route::Game(ids[0]), "Details open now");
}

#[test]
fn cards_for_another_view_or_an_older_start_are_never_shown() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let temp = dat_fixture(&names(3));
    let whole = load_library(&temp.db).unwrap();
    let ids: Vec<i64> = whole.games.iter().map(|g| g.archive.id).collect();
    remember(&temp.db, ids, whole.games.len());
    app.loaded = false;
    let (sender, receiver) = std::sync::mpsc::channel();
    app.backend.rx = receiver;
    app.load_job = Some(7);
    // An older load's cards.
    sender
        .send(crate::gui_v2::backend::Event::StartPage {
            id: 6,
            page: Box::new(start_page::for_start(&temp.db).unwrap()),
        })
        .unwrap();
    app.poll(&context);
    assert!(app.browse_play.start_page.is_none());
    // The shelf opens with a search: the cards were for all games.
    app.filter.search = "mario".into();
    sender
        .send(crate::gui_v2::backend::Event::StartPage {
            id: 7,
            page: Box::new(start_page::for_start(&temp.db).unwrap()),
        })
        .unwrap();
    app.poll(&context);
    assert!(app.browse_play.start_page.is_none());
}

#[test]
fn a_half_written_or_unreadable_file_is_ignored_without_a_word() {
    let _scope = archivefs_core::test_environment::isolate_test_data();
    let temp = dat_fixture(&names(3));
    let whole = load_library(&temp.db).unwrap();
    remember(
        &temp.db,
        whole.games.iter().map(|g| g.archive.id).collect(),
        whole.games.len(),
    );
    let file = start_page::file().unwrap();
    let bytes = std::fs::read(&file).unwrap();
    std::fs::write(&file, &bytes[..bytes.len() / 2]).unwrap();
    assert!(start_page::for_start(&temp.db).is_none());
    std::fs::write(&file, b"\xff\xfe not json").unwrap();
    assert!(start_page::for_start(&temp.db).is_none());
}

#[test]
fn without_a_remembered_page_the_first_cards_come_live_in_title_order_never_verified() {
    let _scope = archivefs_core::test_environment::isolate_test_data();
    let temp = dat_fixture(&names(5));
    audit_and_save(&temp);
    let whole = load_library(&temp.db).unwrap();
    let page = start_page::live(&temp.db).expect("a live first page");
    assert_eq!(page.total, None, "not counted yet: no number is shown");
    let ids = page.ids();
    let first: Vec<i64> = (whole.games.iter())
        .take(ids.len())
        .map(|g| g.archive.id)
        .collect();
    assert_eq!(*ids, first, "the whole list's first games, in its order");
    for game in &page.library.games {
        assert!(game.checks_pending && game.dat_exact.is_none());
        assert_eq!(
            game.not_here(),
            Some(crate::gui_v2::library::CHECKING_STORAGE)
        );
    }
    assert!(
        start_page::view_of(&Filter::default(), false, false).as_ref() == Some(&page.view),
        "for the title view a start opens with"
    );
}

#[test]
fn storage_never_holds_back_the_first_rows_and_unanswered_storage_is_never_missing() {
    let temp = dat_fixture(&names(3));
    let (first, _rest) = crate::gui_v2::backend::library_first_rows(&temp.db).unwrap();
    // The first rows looked at no storage at all: every row waits for it.
    for game in &first.games {
        assert!(game.storage_pending);
        assert_eq!(
            game.not_here(),
            Some(crate::gui_v2::library::CHECKING_STORAGE)
        );
        assert!(!game.known_missing());
    }
    // A load that ends before storage answered: not confirmed, never missing.
    let mut failed = first.clone();
    for game in &mut failed.games {
        game.archive.last_verified_missing_at = Some("2026-12-01T00:00:00Z".into());
    }
    failed.checks_failed();
    for game in &failed.games {
        assert!(!game.storage_pending);
        assert!(!game.known_missing(), "a Missing mark nobody could confirm");
        assert_ne!(game.not_here(), Some("Missing file"));
    }
}

#[test]
fn only_a_start_page_says_games_are_still_arriving_every_library_with_all_rows_does_not() {
    let _scope = archivefs_core::test_environment::isolate_test_data();
    let temp = dat_fixture(&names(4));
    audit_and_save(&temp);
    // A live first page and a remembered one hold only some rows.
    let live = start_page::live(&temp.db).expect("a live first page");
    assert!(live.library.still_loading());
    let whole = load_library(&temp.db).unwrap();
    remember(
        &temp.db,
        whole.games.iter().map(|g| g.archive.id).collect(),
        whole.games.len(),
    );
    let remembered = start_page::for_start(&temp.db).expect("the remembered page");
    assert!(remembered.library.still_loading());
    // The first rows hold every row; so do a completed and a failed load.
    let (first, rest) = crate::gui_v2::backend::library_first_rows(&temp.db).unwrap();
    assert!(!first.still_loading());
    let mut failed = first.clone();
    failed.checks_failed();
    assert!(!failed.still_loading(), "a load whose second part failed");
    let mut done = first.clone();
    if let Some(rest) = rest {
        crate::gui_v2::backend::library_add_the_rest(
            &mut done,
            rest,
            &temp.db,
            &Default::default(),
        )
        .unwrap();
    }
    assert!(!done.still_loading());
    assert!(!whole.still_loading());
}

/// Starts a load in `app` that waits for its first rows, with `page` shown.
fn show_start_page(
    context: &egui::Context,
    app: &mut App,
    page: start_page::StartPage,
) -> (std::sync::mpsc::Sender<crate::gui_v2::backend::Event>, u64) {
    app.loaded = false;
    app.library = Arc::new(Library::default());
    let (sender, receiver) = std::sync::mpsc::channel();
    app.backend.rx = receiver;
    let id = app.activity.queue_with(
        "Loading library",
        Route::BrowsePlay,
        activity::CancelPolicy::SafeNow,
    );
    app.load_job = Some(id);
    sender
        .send(crate::gui_v2::backend::Event::StartPage {
            id,
            page: Box::new(page),
        })
        .unwrap();
    app.poll(context);
    app.router.current = Route::BrowsePlay;
    frame(context, app, [1400.0, 900.0]);
    (sender, id)
}

/// `count` made-up rows (titles "Game 00000"…), all on one source.
fn many_archives(
    template: &archivefs_core::PersistedArchive,
    count: usize,
) -> Vec<archivefs_core::PersistedArchive> {
    (0..count)
        .map(|n| {
            let mut archive = template.clone();
            archive.id = 1_000_000 + n as i64;
            archive.display_name = format!("Game {n:05}");
            archive.normalized_name = archive.display_name.to_lowercase();
            archive.relative_path = format!("Game {n:05}.zip").into();
            archive.absolute_path = template
                .absolute_path
                .with_file_name(format!("Game {n:05}.zip"));
            archive
        })
        .collect()
}

#[test]
fn a_removed_folder_is_never_on_the_live_page_and_an_unknown_card_never_empties_the_shelf() {
    let _scope = archivefs_core::test_environment::isolate_test_data();
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let temp = dat_fixture(&names(4));
    audit_and_save(&temp);
    let whole = load_library(&temp.db).unwrap();
    // The folder is removed from the settings: its rows stay in the database.
    rusqlite::Connection::open(&temp.db)
        .unwrap()
        .execute(
            "UPDATE source_folders SET removed_from_config_at = '2026-12-01T00:00:00Z'",
            [],
        )
        .unwrap();
    assert!(
        start_page::live(&temp.db).is_none(),
        "no card from a removed folder"
    );
    rusqlite::Connection::open(&temp.db)
        .unwrap()
        .execute(
            "UPDATE source_folders SET removed_from_config_at = NULL",
            [],
        )
        .unwrap();

    // A page holding one card the whole library does not list.
    let page = start_page::live(&temp.db).unwrap();
    let mut archives: Vec<_> = page
        .library
        .games
        .iter()
        .map(|g| g.archive.clone())
        .collect();
    let mut stranger = archives[0].clone();
    stranger.id = 987_654;
    stranger.display_name = "0 Not listed".into();
    archives.push(stranger);
    let library = Library::new(archives);
    let indices = (0..library.games.len()).collect::<Vec<_>>();
    let page = start_page::StartPage {
        library: Arc::new(library),
        indices: Arc::new(indices),
        total: None,
        view: page.view.clone(),
        systems: None,
    };
    let (sender, id) = show_start_page(&context, &mut app, page);
    let (first, _rest) = crate::gui_v2::backend::library_first_rows(&temp.db).unwrap();
    sender
        .send(crate::gui_v2::backend::Event::FirstRows {
            id,
            library: Arc::new(first),
        })
        .unwrap();
    app.poll(&context);
    let kept: Vec<i64> = (app.browse_play.indices.iter())
        .map(|&i| app.library.games[i].archive.id)
        .collect();
    assert_eq!(kept.len(), whole.games.len(), "every listed card kept");
    assert!(!kept.contains(&987_654));
}

#[test]
fn a_game_marked_missing_on_an_away_drive_is_never_called_missing_before_or_after_its_storage_answers()
 {
    let temp = dat_fixture(&names(3));
    let (mut first, _rest) = crate::gui_v2::backend::library_first_rows(&temp.db).unwrap();
    for game in &mut first.games {
        game.archive.last_verified_missing_at = Some("2026-12-01T00:00:00Z".into());
    }
    // Before storage answered: no missing claim, count or colour.
    assert!(first.games.iter().all(|g| !g.known_missing()));
    assert!(
        first
            .games
            .iter()
            .all(|g| g.not_here() == Some(crate::gui_v2::library::CHECKING_STORAGE))
    );
    assert_eq!(first.known_missing.values().sum::<usize>(), 0);
    // Its drive is away: still not missing, listed as away.
    let folder = first.games[0]
        .archive
        .absolute_path
        .parent()
        .unwrap()
        .to_path_buf();
    first.set_storage(&[archivefs_core::catalogue_health::FolderFinding {
        folder,
        state: archivefs_core::catalogue_health::FolderState::Away,
    }]);
    assert!(
        first
            .games
            .iter()
            .all(|g| !g.known_missing() && g.storage_away())
    );
    assert_eq!(first.known_missing.values().sum::<usize>(), 0);
}

#[test]
fn a_search_typed_before_the_first_answer_never_keeps_the_early_cards_in_a_large_library() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let temp = dat_fixture(&names(1));
    let template = load_library(&temp.db).unwrap().games[0].archive.clone();
    let count = crate::gui_v2::browse_play::IMMEDIATE_FILTER_LIMIT + 50;
    let whole = Library::new(many_archives(&template, count));
    // The live page as the database would give it: the first 300 titles.
    let mut page_library = Library::new(many_archives(&template, 300));
    page_library.mark_checks_pending();
    page_library.mark_storage_pending();
    let page = start_page::StartPage {
        indices: Arc::new((0..300).collect()),
        library: Arc::new(page_library),
        total: None,
        view: start_page::view_of(&Filter::default(), false, false).unwrap(),
        systems: None,
    };
    let (sender, id) = show_start_page(&context, &mut app, page);
    let mut first = whole.clone();
    first.mark_checks_pending();
    sender
        .send(crate::gui_v2::backend::Event::FirstRows {
            id,
            library: Arc::new(first),
        })
        .unwrap();
    app.poll(&context);
    // Large library: the shelf keeps the early cards until the filter answers.
    frame(&context, &mut app, [1400.0, 900.0]);
    assert!(
        app.browse_play.start_shown.is_some(),
        "kept until the answer"
    );
    assert_eq!(app.browse_play.indices.len(), 300);
    // A search typed now gets its own answer, never the early cards.
    app.filter.search = "Game 00007".into();
    let strings = text(&frame(&context, &mut app, [1400.0, 900.0]));
    assert!(app.browse_play.start_shown.is_none());
    assert!(
        !strings
            .iter()
            .any(|s| s == crate::gui_v2::browse_play::START_PAGE_NOTE)
    );
    assert_ne!(app.browse_play.indices.len(), 300, "not the early cards");
}

#[test]
fn the_note_about_a_game_no_longer_listed_stays_until_the_next_action() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let temp = dat_fixture(&names(3));
    app.library = Arc::new(load_library(&temp.db).unwrap());
    app.loaded = true;
    app.router.current = Route::BrowsePlay;
    app.browse_play.focused_not_listed = true;
    for _ in 0..4 {
        let strings = text(&frame(&context, &mut app, [1400.0, 900.0]));
        assert!(
            strings
                .iter()
                .any(|s| s == crate::gui_v2::browse_play::FOCUSED_NOT_LISTED),
            "still said, frame after frame"
        );
    }
    frame_with_events(
        &context,
        &mut app,
        [1400.0, 900.0],
        vec![egui::Event::Key {
            key: egui::Key::ArrowRight,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        }],
    );
    let strings = text(&frame(&context, &mut app, [1400.0, 900.0]));
    assert!(
        !strings
            .iter()
            .any(|s| s == crate::gui_v2::browse_play::FOCUSED_NOT_LISTED)
    );
}

#[test]
fn when_a_missing_game_leaves_the_list_at_completion_the_view_stays_on_the_same_game() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let temp = dat_fixture(&names(1));
    let template = load_library(&temp.db).unwrap().games[0].archive.clone();
    let count = crate::gui_v2::browse_play::IMMEDIATE_FILTER_LIMIT + 50;
    let mut archives = many_archives(&template, count);
    // One game near the top was gone at the last scan; its storage is there.
    archives[3].last_verified_missing_at = Some("2026-12-01T00:00:00Z".into());
    let mut first = Library::new(archives.clone());
    first.mark_storage_pending();
    // A list that still holds the missing one (an older shelf).
    let shown_first: Vec<usize> = (0..first.games.len()).collect();
    let anchor = first.games[5_000].archive.id;
    app.library = Arc::new(first);
    app.loaded = true;
    app.browse_play.indices = Arc::new(shown_first);
    app.browse_play.top_visible = Some(anchor);
    app.browse_play.at_top = false;
    app.browse_play.focused_card = None;
    app.browse_play_remember_place();
    // Completion: storage answered, the missing game is hidden.
    let mut done = Library::new(archives);
    done.set_storage(&[]);
    let shown_done: Vec<usize> = (0..done.games.len())
        .filter(|&i| !done.games[i].known_missing())
        .collect();
    assert_eq!(shown_done.len(), count - 1, "one game left the list");
    app.library = Arc::new(done);
    app.browse_play.indices = Arc::new(shown_done.clone());
    app.browse_play.reset_scroll = false;
    app.browse_play_check_place();
    let position = app
        .browse_play
        .scroll_to
        .expect("the place is kept, not reset");
    assert!(!app.browse_play.reset_scroll, "never back to the top");
    assert_eq!(
        app.library.games[shown_done[position]].archive.id, anchor,
        "the same game at the top of the view"
    );
    assert_eq!(
        app.browse_play.focus_game, None,
        "no focus to a card that had none"
    );

    // The anchor itself gone: the nearest one after it that remains.
    let gone = app.library.games[shown_done[position]].archive.id;
    app.browse_play.top_visible = Some(gone);
    app.browse_play_remember_place();
    let without: Vec<usize> = shown_done
        .iter()
        .copied()
        .filter(|&i| app.library.games[i].archive.id != gone)
        .collect();
    app.browse_play.indices = Arc::new(without.clone());
    app.browse_play_check_place();
    let next = app.browse_play.scroll_to.expect("kept");
    assert_eq!(next, position, "the game after it moved up into its place");
    assert!(!app.browse_play.reset_scroll);
}

#[test]
fn a_shelf_that_was_never_scrolled_stays_at_the_top_when_games_arrive_before_the_first_card() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let temp = dat_fixture(&names(1));
    let template = load_library(&temp.db).unwrap().games[0].archive.clone();
    let archives = many_archives(&template, 100);
    let library = Library::new(archives);
    // The early cards started at the 10th game; the whole list starts at the 1st.
    app.library = Arc::new(library);
    app.loaded = true;
    app.browse_play.indices = Arc::new((10..100).collect());
    app.browse_play.top_visible = Some(app.library.games[10].archive.id);
    app.browse_play.at_top = true;
    app.browse_play.focused_card = None;
    app.browse_play_remember_place();
    app.browse_play.indices = Arc::new((0..100).collect());
    app.browse_play.reset_scroll = false;
    app.browse_play_check_place();
    assert!(app.browse_play.reset_scroll, "still at the very top");
    assert_eq!(app.browse_play.scroll_to, None);
    assert_eq!(app.browse_play.focus_game, None);
}

#[test]
fn a_game_marked_missing_is_left_out_until_its_storage_answers_never_listed_and_taken_away() {
    let temp = dat_fixture(&names(1));
    let template = load_library(&temp.db).unwrap().games[0].archive.clone();
    let mut archives = many_archives(&template, 6);
    archives[1].last_verified_missing_at = Some("2026-12-01T00:00:00Z".into());
    archives[4].last_verified_missing_at = Some("2026-12-01T00:00:00Z".into());
    let listed = |library: &Library| -> Vec<i64> {
        (library.filter(&Filter::default()).iter())
            .map(|&i| library.games[i].archive.id)
            .collect()
    };
    let marked = [archives[1].id, archives[4].id];
    // Storage not looked at yet: the marked games cannot be judged, so they
    // are not listed (and nothing is called missing).
    let mut first = Library::new(archives.clone());
    first.mark_storage_pending();
    let early = listed(&first);
    assert_eq!(early.len(), 4);
    assert!(marked.iter().all(|id| !early.contains(id)));
    assert!(first.games.iter().all(|g| !g.known_missing()));
    // Gone indeed (storage there, file not): still not listed.
    let mut gone = Library::new(archives.clone());
    gone.set_storage(&[]);
    assert_eq!(listed(&gone), early, "nothing taken away");
    // Its drive is away: listed now, as unavailable, added, never removed.
    let folder = archives[1].absolute_path.parent().unwrap().to_path_buf();
    let mut away = Library::new(archives.clone());
    away.set_storage(&[archivefs_core::catalogue_health::FolderFinding {
        folder,
        state: archivefs_core::catalogue_health::FolderState::Away,
    }]);
    let later = listed(&away);
    assert!(early.iter().all(|id| later.contains(id)), "only added");
    assert!(marked.iter().all(|id| later.contains(id)));
    // "Show missing" and Needs attention still list every game at once.
    let filter = Filter {
        show_missing: true,
        ..Filter::default()
    };
    assert_eq!(first.filter(&filter).len(), 6);
}

#[test]
fn the_whole_list_replacing_the_early_cards_keeps_the_first_visible_game_not_the_pixels() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let temp = dat_fixture(&names(1));
    let template = load_library(&temp.db).unwrap().games[0].archive.clone();
    let count = crate::gui_v2::browse_play::IMMEDIATE_FILTER_LIMIT + 50;
    let mut archives = many_archives(&template, count);
    // Two games above the visible place were gone at the last scan.
    archives[20].last_verified_missing_at = Some("2026-12-01T00:00:00Z".into());
    archives[40].last_verified_missing_at = Some("2026-12-01T00:00:00Z".into());
    let mut page_library = Library::new(archives[..300].to_vec());
    page_library.mark_checks_pending();
    page_library.mark_storage_pending();
    let page = start_page::StartPage {
        indices: Arc::new((0..300).collect()),
        library: Arc::new(page_library),
        total: None,
        view: start_page::view_of(&Filter::default(), false, false).unwrap(),
        systems: None,
    };
    let (sender, id) = show_start_page(&context, &mut app, page);
    let mut first = Library::new(archives);
    first.mark_checks_pending();
    first.mark_storage_pending();
    sender
        .send(crate::gui_v2::backend::Event::FirstRows {
            id,
            library: Arc::new(first),
        })
        .unwrap();
    app.poll(&context);
    frame(&context, &mut app, [1400.0, 900.0]);
    assert!(app.browse_play.start_shown.is_some(), "early cards kept");
    // The person has scrolled down to the 100th early card.
    app.browse_play.scroll_to = Some(100);
    frame(&context, &mut app, [1400.0, 900.0]);
    frame(&context, &mut app, [1400.0, 900.0]);
    assert!(!app.browse_play.at_top, "scrolled");
    let anchor = app.browse_play.top_visible.expect("a game at the top");
    let early_position = (anchor - 1_000_000) as usize;
    assert!((50..=100).contains(&early_position), "{early_position}");
    // The list request goes out; its answer is what the worker would send.
    app.filter_dirty = Some(std::time::Instant::now() - std::time::Duration::from_secs(1));
    app.poll(&context);
    assert!(app.filter_inflight, "the list was asked for");
    sender
        .send(crate::gui_v2::backend::Event::Finished {
            id: crate::gui_v2::backend::LIST_REQUEST_ID,
            outcome: Ok(crate::gui_v2::backend::Payload::Filter {
                indices: app.library.filter(&app.filter),
                generation: app.filter_generation,
            }),
        })
        .unwrap();
    app.poll(&context);
    frame(&context, &mut app, [1400.0, 900.0]);
    assert!(app.browse_play.start_shown.is_none(), "the answer arrived");
    frame(&context, &mut app, [1400.0, 900.0]);
    frame(&context, &mut app, [1400.0, 900.0]);
    let games = &app.library.games;
    let ids: Vec<i64> = (app.browse_play.indices.iter())
        .map(|&i| games[i].archive.id)
        .collect();
    assert_eq!(ids.len(), count - 2, "the two unjudged games are left out");
    let position = ids.iter().position(|&i| i == anchor).unwrap();
    assert_eq!(position, early_position - 2, "two places moved up");
    // The same game is still in the top row: kept by game, not by pixels.
    let top = app.browse_play.top_visible.expect("a game at the top");
    let top_position = ids.iter().position(|&i| i == top).unwrap();
    assert!(
        top_position <= position && position - top_position < 12,
        "top row starts at {top_position}, the game is at {position}"
    );
    assert!(!app.browse_play.at_top, "never back to the top");
}

#[test]
fn the_wide_layout_measures_its_systems_rows_and_an_older_file_still_reads() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let temp = dat_fixture(&names(3));
    app.library = Arc::new(load_library(&temp.db).unwrap());
    app.loaded = true;
    app.router.current = Route::BrowsePlay;
    frame(&context, &mut app, [1920.0, 1080.0]);
    frame(&context, &mut app, [1920.0, 1080.0]);
    let (width, height) = app
        .browse_play
        .systems_measured
        .expect("the wide layout drew its systems rows");
    assert!(width > 1000.0 && height > 0.0, "{width} {height}");
    // A file written before the height was kept: still used, one row reserved.
    let old = serde_json::json!({
        "stamp": {"program": "p", "database": "d", "counter": 1, "renames": "none", "installed": "i"},
        "view": start_page::view_of(&Filter::default(), false, false).unwrap(),
        "total": 3,
        "ids": [1, 2, 3],
    });
    let remembered: Remembered = serde_json::from_value(old).unwrap();
    assert_eq!(remembered.systems, None);
}

#[test]
fn a_library_still_loading_never_says_0_games() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.loaded = false;
    app.library = Arc::new(Library::default());
    app.router.current = Route::BrowsePlay;
    let strings = text(&frame(&context, &mut app, [1400.0, 900.0]));
    assert!(
        strings
            .iter()
            .any(|s| s == crate::gui_v2::browse_play::COUNTING_GAMES),
        "{strings:?}"
    );
    assert!(!strings.iter().any(|s| s == "0 games"), "{strings:?}");
}

/// Where `needle` is drawn in `output` (its first appearance).
fn drawn_at(output: &egui::FullOutput, needle: &str) -> Option<egui::Rect> {
    fn visit(shape: &egui::Shape, needle: &str) -> Option<egui::Rect> {
        match shape {
            egui::Shape::Text(t) if t.galley.text() == needle => {
                Some(egui::Rect::from_min_size(t.pos, t.galley.size()))
            }
            egui::Shape::Vec(v) => v.iter().find_map(|s| visit(s, needle)),
            _ => None,
        }
    }
    output.shapes.iter().find_map(|s| visit(&s.shape, needle))
}

/// A large library showing only its first rows, as at a start: the app,
/// its context, the load's sender and id, the rows and the last frame.
fn loading_with_first_rows() -> (
    egui::Context,
    App,
    std::sync::mpsc::Sender<crate::gui_v2::backend::Event>,
    u64,
    Vec<archivefs_core::PersistedArchive>,
    egui::FullOutput,
) {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let temp = dat_fixture(&names(1));
    let template = load_library(&temp.db).unwrap().games[0].archive.clone();
    let count = crate::gui_v2::browse_play::IMMEDIATE_FILTER_LIMIT + 50;
    let archives = many_archives(&template, count);
    let mut page_library = Library::new(archives[..300].to_vec());
    page_library.mark_checks_pending();
    page_library.mark_storage_pending();
    let page = start_page::StartPage {
        indices: Arc::new((0..300).collect()),
        library: Arc::new(page_library),
        total: None,
        view: start_page::view_of(&Filter::default(), false, false).unwrap(),
        systems: None,
    };
    let (sender, id) = show_start_page(&context, &mut app, page);
    let mut first = Library::new(archives.clone());
    first.mark_checks_pending();
    first.mark_storage_pending();
    sender
        .send(crate::gui_v2::backend::Event::FirstRows {
            id,
            library: Arc::new(first),
        })
        .unwrap();
    app.poll(&context);
    let size = [1400.0, 900.0];
    let shown = frame(&context, &mut app, size);
    assert!(app.browse_play.start_shown.is_some(), "only the first rows");
    assert!(!app.library.settled(), "the list is still loading");
    (context, app, sender, id, archives, shown)
}

/// A click into the drawn "Search games" box, as a person does.
fn click_search(context: &egui::Context, app: &mut App, shown: &egui::FullOutput) {
    let size = [1400.0, 900.0];
    let at = drawn_at(shown, "Search games")
        .expect("the search box is drawn while loading")
        .center();
    let button = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    frame_with_events(
        context,
        app,
        size,
        vec![egui::Event::PointerMoved(at), button(true)],
    );
    frame_with_events(context, app, size, vec![button(false)]);
    frame(context, app, size);
}

#[test]
fn a_click_into_the_search_while_loading_focuses_it() {
    let (context, mut app, _sender, _id, _archives, shown) = loading_with_first_rows();
    click_search(&context, &mut app, &shown);
    assert!(context.text_edit_focused(), "the click focuses the search");
}

#[test]
fn every_letter_typed_while_loading_is_kept_and_the_box_keeps_the_focus() {
    let (context, mut app, _sender, _id, _archives, shown) = loading_with_first_rows();
    click_search(&context, &mut app, &shown);
    let mut typed = String::new();
    for letters in ["G", "ame", " ", "0000", "7"] {
        frame_with_events(
            &context,
            &mut app,
            [1400.0, 900.0],
            vec![egui::Event::Text(letters.into())],
        );
        typed.push_str(letters);
        assert_eq!(app.filter.search, typed, "after {letters:?}");
        assert!(context.text_edit_focused(), "focus after {letters:?}");
    }
}

#[test]
fn letters_typed_into_the_search_while_only_the_first_rows_are_there_stay_and_are_answered() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let temp = dat_fixture(&names(1));
    let template = load_library(&temp.db).unwrap().games[0].archive.clone();
    let count = crate::gui_v2::browse_play::IMMEDIATE_FILTER_LIMIT + 50;
    let archives = many_archives(&template, count);
    let mut page_library = Library::new(archives[..300].to_vec());
    page_library.mark_checks_pending();
    page_library.mark_storage_pending();
    let page = start_page::StartPage {
        indices: Arc::new((0..300).collect()),
        library: Arc::new(page_library),
        total: None,
        view: start_page::view_of(&Filter::default(), false, false).unwrap(),
        systems: None,
    };
    let (sender, id) = show_start_page(&context, &mut app, page);
    let mut first = Library::new(archives.clone());
    first.mark_checks_pending();
    first.mark_storage_pending();
    sender
        .send(crate::gui_v2::backend::Event::FirstRows {
            id,
            library: Arc::new(first),
        })
        .unwrap();
    app.poll(&context);
    let size = [1400.0, 900.0];
    let shown = frame(&context, &mut app, size);
    assert!(app.browse_play.start_shown.is_some(), "only the first rows");
    assert!(!app.library.settled(), "the list is still loading");
    // A click into the search box, as a person does.
    let at = drawn_at(&shown, "Search games")
        .expect("the search box is drawn while loading")
        .center();
    let button = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    frame_with_events(
        &context,
        &mut app,
        size,
        vec![egui::Event::PointerMoved(at), button(true)],
    );
    frame_with_events(&context, &mut app, size, vec![button(false)]);
    frame(&context, &mut app, size);
    assert!(context.text_edit_focused(), "the click focuses the search");
    // Letters typed while loading, one at a time and in a burst.
    for letters in ["G", "ame", " ", "0000", "7"] {
        frame_with_events(
            &context,
            &mut app,
            size,
            vec![egui::Event::Text(letters.into())],
        );
    }
    assert_eq!(app.filter.search, "Game 00007", "every letter is kept");
    assert!(context.text_edit_focused(), "the box keeps the focus");
    let answered = |app: &mut App| {
        for _ in 0..500 {
            app.poll(&context);
            frame(&context, app, size);
            if !app.filter_inflight
                && app.filter_dirty.is_none()
                && app.browse_play.start_shown.is_none()
                && app.browse_play.indices.len() == 1
            {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        false
    };
    assert!(
        answered(&mut app),
        "the search is answered on the first rows"
    );
    // The whole list arrives: the text, the focus and the answer stay.
    sender
        .send(crate::gui_v2::backend::Event::Finished {
            id,
            outcome: Ok(crate::gui_v2::backend::Payload::Library(Arc::new(
                Library::new(archives),
            ))),
        })
        .unwrap();
    app.poll(&context);
    assert!(app.library.settled(), "the whole list is in");
    assert!(answered(&mut app), "answered again on the whole list");
    assert_eq!(app.filter.search, "Game 00007");
    assert!(context.text_edit_focused(), "still typing in the box");
    let game = &app.library.games[app.browse_play.indices[0]];
    assert_eq!(game.archive.id, 1_000_007, "the game searched for");
}

/// How many lines the "first games" note takes in `output`.
fn note_rows(output: &egui::FullOutput) -> Option<usize> {
    fn visit(shape: &egui::Shape) -> Option<usize> {
        match shape {
            egui::Shape::Text(t)
                if t.galley.text() == crate::gui_v2::browse_play::START_PAGE_NOTE =>
            {
                Some(t.galley.rows.len())
            }
            egui::Shape::Vec(v) => v.iter().find_map(visit),
            _ => None,
        }
    }
    output.shapes.iter().find_map(|s| visit(&s.shape))
}

#[test]
fn a_damaged_remembered_systems_height_never_pushes_the_cards_off_the_page() {
    use crate::gui_v2::browse_play::reserved_systems_height as kept;
    let one_row = 40.0;
    assert_eq!(kept(120.0, one_row), 120.0, "a sensible height is kept");
    assert_eq!(kept(0.0, one_row), 0.0);
    assert_eq!(kept(400.0, one_row), 400.0);
    for damaged in [f32::NAN, f32::INFINITY, -f32::INFINITY, -5.0, 401.0, 1.0e9] {
        assert_eq!(kept(damaged, one_row), one_row, "{damaged}");
    }
}

#[test]
fn the_first_card_stays_in_place_when_the_letters_take_the_place_of_the_note() {
    // Compact (below 920 high).
    let (moved, _) = first_card_move([1400.0, 900.0], None);
    assert!(
        moved.abs() < 0.5,
        "compact: the first card moved {moved} px"
    );
    // Wide, with the systems height remembered from a complete list.
    let (_, measured) = first_card_move([1400.0, 1000.0], None);
    assert!(measured.is_some(), "measured when complete");
    let (moved, _) = first_card_move([1400.0, 1000.0], measured);
    assert!(moved.abs() < 0.5, "wide: the first card moved {moved} px");
}

/// How far the first card moves when the whole list's answer replaces the
/// early cards, and the systems height measured after it.
fn first_card_move(size: [f32; 2], systems: Option<(f32, f32)>) -> (f32, Option<(f32, f32)>) {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let temp = dat_fixture(&names(1));
    let template = load_library(&temp.db).unwrap().games[0].archive.clone();
    let count = crate::gui_v2::browse_play::IMMEDIATE_FILTER_LIMIT + 50;
    let archives = many_archives(&template, count);
    let mut page_library = Library::new(archives[..300].to_vec());
    page_library.mark_checks_pending();
    page_library.mark_storage_pending();
    let page = start_page::StartPage {
        indices: Arc::new((0..300).collect()),
        library: Arc::new(page_library),
        total: Some(count),
        view: start_page::view_of(&Filter::default(), false, false).unwrap(),
        systems,
    };
    let (sender, id) = show_start_page(&context, &mut app, page);
    let mut first = Library::new(archives);
    first.mark_checks_pending();
    first.mark_storage_pending();
    sender
        .send(crate::gui_v2::backend::Event::FirstRows {
            id,
            library: Arc::new(first),
        })
        .unwrap();
    app.poll(&context);
    frame(&context, &mut app, size);
    let before = frame(&context, &mut app, size);
    assert!(app.browse_play.start_shown.is_some(), "the early cards");
    let card = drawn_at(&before, "Game 00000")
        .expect("the first card")
        .top();
    assert!(drawn_at(&before, "#").is_none(), "no letters yet");
    app.filter_dirty = Some(std::time::Instant::now() - std::time::Duration::from_secs(1));
    for _ in 0..500 {
        app.poll(&context);
        frame(&context, &mut app, size);
        if app.browse_play.start_shown.is_none() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(app.browse_play.start_shown.is_none(), "the answer arrived");
    frame(&context, &mut app, size);
    let after = frame(&context, &mut app, size);
    assert!(drawn_at(&after, "#").is_some(), "the letters are there");
    let moved = drawn_at(&after, "Game 00000")
        .expect("the first card")
        .top();
    (moved - card, app.browse_play.systems_measured)
}
