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
    let strings = text(&frame(&context, &mut app, [1400.0, 900.0]));
    assert!(
        strings
            .iter()
            .any(|s| s == crate::gui_v2::browse_play::START_PAGE_NOTE)
    );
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
