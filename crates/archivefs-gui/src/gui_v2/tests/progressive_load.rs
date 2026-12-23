//! A library load shows every game first and completes their catalogue
//! results in place. Until then nothing reads as verified, failed or "no
//! match", and completing the rows keeps the person's place.
use super::*;
use crate::gui_v2::dat_exact_tests::{audit_and_save, catalogues, fixture as dat_fixture, names};
use crate::gui_v2::library::{CHECKING, CHECKING_CATALOGUE, CHECKING_MATCHES};

fn ids(library: &Library) -> Vec<i64> {
    library.games.iter().map(|game| game.archive.id).collect()
}

#[test]
fn first_rows_never_say_verified_and_the_rest_completes_them_in_the_same_order() {
    let temp = dat_fixture(&names(5));
    audit_and_save(&temp);
    let whole = crate::gui_v2::dat_exact_tests::load_library(&temp.db).unwrap();
    assert!(whole.settled());
    let verified: Vec<i64> = (whole.games.iter())
        .filter(|game| game.dat_exact.is_some())
        .map(|game| game.archive.id)
        .collect();
    assert!(!verified.is_empty(), "the fixture has verified games");

    let (mut first, rest) = super::backend::library_first_rows(&temp.db).unwrap();
    assert_eq!(ids(&first), ids(&whole), "every game, in the final order");
    assert!(first.checks_pending() && !first.settled());
    for game in &first.games {
        assert!(game.dat_exact.is_none());
        assert_eq!(game.dat_identity_summary(), CHECKING);
        assert_ne!(game.identity_summary(), "Verified");
        assert_ne!(game.identity_summary(), "No catalogue match");
        if !game.identified {
            assert_eq!(game.status(), CHECKING_CATALOGUE);
        }
    }
    assert_eq!(first.verification.text(), CHECKING_MATCHES);
    let problems = super::problems::ProblemSummary::from_library(&first, None);
    assert!(problems.checks_pending, "no Problems figure is final yet");

    super::backend::library_add_the_rest(
        &mut first,
        rest.expect("more to read"),
        &temp.db,
        &catalogues(&temp.db).unwrap(),
    )
    .unwrap();
    assert!(first.settled());
    assert_eq!(ids(&first), ids(&whole));
    for game in &first.games {
        assert!(!game.checks_pending);
        assert_eq!(
            game.dat_exact.is_some(),
            verified.contains(&game.archive.id),
            "the same verdicts as a whole load"
        );
    }
    assert_eq!(first.verification, whole.verification);
}

#[test]
fn completing_the_first_rows_keeps_the_open_game_and_replaces_the_library_once() {
    let context = egui::Context::default();
    let temp = dat_fixture(&names(3));
    audit_and_save(&temp);
    let (first, rest) = super::backend::library_first_rows(&temp.db).unwrap();
    let mut whole = first.clone();
    super::backend::library_add_the_rest(
        &mut whole,
        rest.unwrap(),
        &temp.db,
        &catalogues(&temp.db).unwrap(),
    )
    .unwrap();

    let mut app = fixture(&context);
    let id = app.activity.queue_with(
        "Loading library",
        Route::BrowsePlay,
        activity::CancelPolicy::SafeNow,
    );
    let number = app.library_number;
    app.first_rows_arrived(id, Arc::new(first));
    assert_eq!(app.library_number, number + 1);
    assert!(app.loaded && app.library.checks_pending());
    let open = app.library.games[1].archive.id;
    app.router.current = Route::Game(open);
    app.browse_play.indices = Arc::new((0..app.library.games.len()).collect());

    app.library_loaded(id, Arc::new(whole));
    assert_eq!(app.library_number, number + 1, "completed in place");
    assert_eq!(app.router.current, Route::Game(open), "Details stay open");
    assert!(app.library.settled());
    assert!(app.browse_play.place.is_some(), "the list position is kept");
}

#[test]
fn a_press_on_find_duplicates_waits_for_the_catalogue_results() {
    let context = egui::Context::default();
    let temp = dat_fixture(&names(2));
    let (first, _rest) = super::backend::library_first_rows(&temp.db).unwrap();
    let mut app = fixture(&context);
    app.first_rows_arrived(1, Arc::new(first));
    app.start_duplicate_scan();
    assert!(
        app.duplicate_job.is_none(),
        "nothing compared without hashes"
    );
    assert!(app.duplicates_after_checks);
}

#[test]
fn first_rows_are_shown_only_for_the_current_load_and_never_over_a_shown_library() {
    let context = egui::Context::default();
    let temp = dat_fixture(&names(2));
    audit_and_save(&temp);
    let whole = crate::gui_v2::dat_exact_tests::load_library(&temp.db).unwrap();
    let (first, _rest) = super::backend::library_first_rows(&temp.db).unwrap();
    let first = Arc::new(first);
    let mut app = fixture(&context);
    let (sender, receiver) = std::sync::mpsc::channel();
    app.backend.rx = receiver;

    // An older load's part is dropped.
    app.load_job = Some(5);
    sender
        .send(super::backend::Event::FirstRows {
            id: 4,
            library: first.clone(),
        })
        .unwrap();
    app.poll(&context);
    assert!(!app.loaded, "not the load the window waits for");

    // A reload of a library on screen keeps its verdicts until it is whole.
    app.library = Arc::new(whole);
    app.loaded = true;
    sender
        .send(super::backend::Event::FirstRows {
            id: 5,
            library: first,
        })
        .unwrap();
    app.poll(&context);
    assert!(app.library.settled());
    assert!(
        app.library
            .games
            .iter()
            .any(|game| game.dat_exact.is_some())
    );
}
