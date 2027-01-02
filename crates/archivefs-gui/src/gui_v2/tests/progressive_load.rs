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
    // Problems are not counted from games still being checked.
    app.start_problem_summary();
    assert!(
        app.problem_summary_job.is_none(),
        "not started before the results"
    );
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
    // A start: no library on screen yet (the fixture has one).
    app.loaded = false;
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

#[test]
fn folder_pages_read_again_once_at_completion_not_for_the_first_rows() {
    let context = egui::Context::default();
    let temp = dat_fixture(&names(2));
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
    // A start: no library on screen yet (the fixture has one).
    app.loaded = false;
    let (sender, receiver) = std::sync::mpsc::channel();
    app.backend.rx = receiver;
    let id = app.activity.queue_with(
        "Loading library",
        Route::BrowsePlay,
        activity::CancelPolicy::SafeNow,
    );
    app.load_job = Some(id);
    app.folder_systems.loaded = true;
    app.library_folders.loaded = true;
    sender
        .send(super::backend::Event::FirstRows {
            id,
            library: Arc::new(first),
        })
        .unwrap();
    app.poll(&context);
    assert!(
        app.loaded && app.library.checks_pending(),
        "first rows shown"
    );
    assert!(
        app.folder_systems.loaded && app.library_folders.loaded,
        "not read again yet"
    );
    sender
        .send(super::backend::Event::Finished {
            id,
            outcome: Ok(super::backend::Payload::Library(Arc::new(whole))),
        })
        .unwrap();
    app.poll(&context);
    assert!(app.library.settled());
    assert!(
        !app.folder_systems.loaded && !app.library_folders.loaded,
        "read again once"
    );
}

#[test]
fn when_the_rest_fails_the_shown_rows_stop_waiting_unverified_and_the_banner_says_part_loaded() {
    let context = egui::Context::default();
    let temp = dat_fixture(&names(3));
    audit_and_save(&temp);
    let (first, _rest) = super::backend::library_first_rows(&temp.db).unwrap();
    let mut failed = first.clone();
    failed.checks_failed();
    let mut app = fixture(&context);
    // A start: no library on screen yet (the fixture has one).
    app.loaded = false;
    // It was read again by itself a few times already: now it is shown.
    app.busy_rereads = 3;
    let (sender, receiver) = std::sync::mpsc::channel();
    app.backend.rx = receiver;
    let id = app.activity.queue_with(
        "Loading library",
        Route::BrowsePlay,
        activity::CancelPolicy::SafeNow,
    );
    app.load_job = Some(id);
    sender
        .send(super::backend::Event::FirstRows {
            id,
            library: Arc::new(first),
        })
        .unwrap();
    app.poll(&context);
    let pressed = app.library.games[0].archive.id;
    crate::gui_v2::browse_play::remember_play(
        &mut app.browse_play.play_after_checks,
        pressed,
        std::time::Instant::now(),
        1,
    );
    sender
        .send(super::backend::Event::RestFailed {
            id,
            library: Arc::new(failed),
        })
        .unwrap();
    sender
        .send(super::backend::Event::Finished {
            id,
            outcome: Err("database is locked".into()),
        })
        .unwrap();
    app.poll(&context);
    assert!(app.loaded && app.library_failure.is_some());
    assert!(app.library.results_failed() && app.library.settled());
    for game in &app.library.games {
        assert!(!game.checks_pending, "no longer Checking…");
        assert!(game.dat_exact.is_none(), "verified by nothing");
        assert_ne!(game.dat_identity_summary(), "Verified");
        assert_ne!(game.dat_identity_summary(), CHECKING);
    }
    assert_eq!(
        app.library.verification.text(),
        crate::gui_v2::library::MATCHES_NOT_READ
    );
    assert!(
        app.browse_play.play_after_checks.is_none(),
        "nothing starts"
    );
    assert_eq!(
        app.browse_play.play_checked_note,
        Some((pressed, crate::gui_v2::browse_play::PLAY_NOT_CHECKED))
    );
    // The banner names the partial load, with Retry.
    app.router.current = Route::BrowsePlay;
    frame(&context, &mut app, [1400.0, 900.0]);
    let shown = text(&frame(&context, &mut app, [1400.0, 900.0]));
    assert!(
        shown
            .iter()
            .any(|line| line == crate::gui_v2::library::PART_LOADED)
    );
    assert!(shown.iter().any(|line| line == "Retry"));
    assert!(
        !shown
            .iter()
            .any(|line| line.starts_with("Showing the last game list"))
    );
}

mod remembered_play {
    use crate::gui_v2::browse_play::{
        PLAY_AFTER_CHECKS_AT_MOST, RememberedStep as Step, remember_play, remembered_play_step,
    };
    use std::time::{Duration, Instant};

    #[test]
    fn a_press_starts_once_when_the_answer_comes_in_time_and_the_card_stayed_in_front() {
        let at = Instant::now();
        let mut memory = None;
        remember_play(&mut memory, 7, at, 10);
        // A second quick press keeps the first: still one game.
        remember_play(&mut memory, 7, at + Duration::from_millis(150), 11);
        for pass in 12..20 {
            let step = remembered_play_step(&mut memory, 7, false, false, at, pass, true);
            assert_eq!(step, Step::Wait);
        }
        let done = at + Duration::from_secs(3);
        assert_eq!(
            remembered_play_step(&mut memory, 7, true, true, done, 20, true),
            Step::Start
        );
        // The memory is used up: the next frame starts nothing.
        assert_eq!(
            remembered_play_step(&mut memory, 7, true, true, done, 21, true),
            Step::Wait
        );
    }

    #[test]
    fn a_dialog_or_another_page_meanwhile_asks_instead_of_starting_behind_it() {
        let at = Instant::now();
        // A dialog over the card while it was checked.
        let mut memory = None;
        remember_play(&mut memory, 7, at, 10);
        remembered_play_step(&mut memory, 7, false, false, at, 11, false);
        let done = at + Duration::from_secs(2);
        assert_eq!(
            remembered_play_step(&mut memory, 7, true, true, done, 12, false),
            Step::Ask
        );
        // Another page: the card was not drawn for many frames.
        let mut memory = None;
        remember_play(&mut memory, 7, at, 10);
        assert_eq!(
            remembered_play_step(&mut memory, 7, true, true, done, 400, true),
            Step::Ask
        );
    }

    #[test]
    fn a_long_check_asks_and_a_refused_play_or_another_game_starts_nothing() {
        let at = Instant::now();
        let mut memory = None;
        remember_play(&mut memory, 7, at, 10);
        let late = at + PLAY_AFTER_CHECKS_AT_MOST + Duration::from_secs(1);
        assert_eq!(
            remembered_play_step(&mut memory, 7, true, true, late, 11, true),
            Step::Ask
        );
        // The usual rules refuse Play (a fix first): nothing starts.
        remember_play(&mut memory, 7, at, 10);
        assert_eq!(
            remembered_play_step(&mut memory, 7, true, false, at, 11, true),
            Step::Wait
        );
        assert!(memory.is_none());
        // Another game selected drops the press.
        remember_play(&mut memory, 7, at, 10);
        remembered_play_step(&mut memory, 8, false, false, at, 11, true);
        assert!(memory.is_none());
    }
}

#[test]
fn completing_a_large_library_never_empties_the_shelf_and_keeps_the_focused_card() {
    let context = egui::Context::default();
    let mut first = Library::new(
        (1..=10_001)
            .map(|id| archive(id, &format!("Game {id:05}"), Some("SNES")))
            .collect(),
    );
    first.mark_checks_pending();
    let mut whole = first.clone();
    whole.checks_done();
    let mut app = fixture(&context);
    app.artwork.index = Some(Arc::new(MediaIndex::default()));
    app.router.current = Route::BrowsePlay;
    let id = app.activity.queue_with(
        "Loading library",
        Route::BrowsePlay,
        activity::CancelPolicy::SafeNow,
    );
    app.first_rows_arrived(id, Arc::new(first));
    // The worker's filter answer for the first rows.
    app.browse_play_indices();
    app.indices = (0..app.library.games.len()).collect();
    app.filter_dirty = None;
    app.filter_inflight = false;
    let shown = app.browse_play_indices();
    assert_eq!(shown.len(), 10_001);
    let focused = app.library.games[5_000].archive.id;
    app.browse_play.focused_card = Some((egui::Id::new("card"), focused));

    app.library_loaded(id, Arc::new(whole));
    let kept = app.browse_play_indices();
    assert_eq!(
        kept.len(),
        10_001,
        "the shelf keeps its list until the new answer"
    );
    assert_eq!(
        app.browse_play.focused_card.map(|(_, game)| game),
        Some(focused)
    );
    let strings = text(&frame(&context, &mut app, [1280.0, 820.0]));
    assert!(
        !strings.iter().any(|s| s.contains("Updating results")),
        "no empty shelf at completion"
    );
    assert!(
        strings.iter().any(|s| s.starts_with("Game 0")),
        "rows still drawn"
    );
}

#[test]
fn no_game_is_offered_for_an_online_lookup_until_its_verification_is_known() {
    let context = egui::Context::default();
    let mut first = Library::new(vec![
        archive(1, "Known", Some("SNES")),
        archive(2, "Mystery", None),
    ]);
    first.mark_checks_pending();
    let mut app = fixture(&context);
    app.library = Arc::new(first.clone());
    app.loaded = true;
    app.router.current = Route::Tool(crate::gui_v2::routes::ToolPage::UnknownGames);
    let strings = text(&frame(&context, &mut app, [1280.0, 820.0]));
    assert!(
        strings
            .iter()
            .any(|s| s == crate::gui_v2::library::LOOKUP_AFTER_CHECKS)
    );
    assert!(
        !strings.iter().any(|s| s.starts_with("Inventory:")),
        "no list yet"
    );

    let mut failed = first;
    failed.checks_failed();
    app.library = Arc::new(failed);
    let strings = text(&frame(&context, &mut app, [1280.0, 820.0]));
    assert!(
        strings
            .iter()
            .any(|s| s == crate::gui_v2::library::LOOKUP_AFTER_FAILED_CHECKS)
    );
    assert!(!strings.iter().any(|s| s.starts_with("Inventory:")));
}

#[test]
fn a_load_that_stops_without_its_rest_still_stops_waiting_and_finds_no_duplicates_without_evidence()
{
    let context = egui::Context::default();
    let temp = dat_fixture(&names(2));
    let (first, _rest) = super::backend::library_first_rows(&temp.db).unwrap();
    let mut app = fixture(&context);
    // A start: no library on screen yet (the fixture has one).
    app.loaded = false;
    let (sender, receiver) = std::sync::mpsc::channel();
    app.backend.rx = receiver;
    let id = app.activity.queue_with(
        "Loading library",
        Route::BrowsePlay,
        activity::CancelPolicy::SafeNow,
    );
    app.load_job = Some(id);
    sender
        .send(super::backend::Event::FirstRows {
            id,
            library: Arc::new(first),
        })
        .unwrap();
    app.poll(&context);
    let pressed = app.library.games[0].archive.id;
    crate::gui_v2::browse_play::remember_play(
        &mut app.browse_play.play_after_checks,
        pressed,
        std::time::Instant::now(),
        1,
    );
    // No RestFailed: the worker stopped (a panic) and only the error came.
    sender
        .send(super::backend::Event::Finished {
            id,
            outcome: Err("the background worker stopped".into()),
        })
        .unwrap();
    app.poll(&context);
    assert!(app.library.results_failed());
    assert!(app.library.games.iter().all(|game| !game.checks_pending));
    assert!(
        app.browse_play.play_after_checks.is_none(),
        "nothing starts"
    );
    // Nothing is compared without the saved evidence.
    app.start_duplicate_scan();
    assert!(app.duplicate_job.is_none());
}

#[test]
fn a_game_installed_between_the_first_rows_and_completion_never_shows_or_starts_another_game() {
    let context = egui::Context::default();
    let mut first = Library::new(
        (1..=50)
            .map(|id| archive(id, &format!("Game {id:02}"), Some("SNES")))
            .collect(),
    );
    first.mark_checks_pending();
    // One more game listed (RPCS3 installed it): it sorts first, so every
    // index the window holds would now name the game before it.
    let mut games: Vec<_> = (1..=50)
        .map(|id| archive(id, &format!("Game {id:02}"), Some("SNES")))
        .collect();
    games.insert(0, archive(100, "Game 00", Some("PS3")));
    let mut whole = Library::new(games);
    whole.checks_done();
    assert!(!first.same_games_as(&whole));

    let mut app = fixture(&context);
    app.router.current = Route::BrowsePlay;
    let id = app.activity.queue_with(
        "Loading library",
        Route::BrowsePlay,
        activity::CancelPolicy::SafeNow,
    );
    let number = app.library_number;
    app.first_rows_arrived(id, Arc::new(first));
    app.browse_play_indices();
    app.indices = (0..app.library.games.len()).collect();
    app.filter_dirty = None;
    app.filter_inflight = false;
    let selected = app.library.games[10].archive.id;
    app.browse_play.focused_card = Some((egui::Id::new("card"), selected));
    app.router.current = Route::Game(selected);

    app.library_loaded(id, Arc::new(whole));
    assert_eq!(
        app.library_number,
        number + 2,
        "an ordinary reload, not in place"
    );
    assert!(
        !app.browse_play.keep_list_until_answer,
        "no old indices kept"
    );
    assert_eq!(
        app.router.current,
        Route::Game(selected),
        "the same game stays open"
    );
    assert!(app.library.game(selected).is_some());
    assert_eq!(
        app.browse_play.focused_card.map(|(_, game)| game),
        Some(selected)
    );
    // Whatever the shelf draws now indexes the new list; never the 50 old
    // positions, which would name the game before each one.
    let shown = app.browse_play_indices();
    assert!(
        shown.is_empty() || shown.len() == 51,
        "shown {}",
        shown.len()
    );
}

/// Seen in a real window: a second load while pictures were being prepared
/// left "Preparing artwork" running for the rest of the session, and new
/// games and identification waited for it for ever.
#[test]
fn a_library_read_again_ends_the_artwork_entry_of_the_rows_before() {
    let context = egui::Context::default();
    let temp = dat_fixture(&names(3));
    let mut app = fixture(&context);
    let (sender, receiver) = std::sync::mpsc::channel();
    app.backend.rx = receiver;
    app.start_artwork_index("Preparing artwork");
    let under_way = app.index_job.expect("pictures are being prepared");
    assert!(app.other_library_work());
    let id = app.activity.queue_with(
        "Loading library",
        Route::BrowsePlay,
        activity::CancelPolicy::SafeNow,
    );
    app.load_job = Some(id);
    let whole = crate::gui_v2::dat_exact_tests::load_library(&temp.db).unwrap();
    sender
        .send(super::backend::Event::Finished {
            id,
            outcome: Ok(super::backend::Payload::Library(Arc::new(whole))),
        })
        .unwrap();
    app.poll(&context);
    assert_ne!(app.index_job, Some(under_way));
    assert!(!app.activity.jobs[&under_way].active(), "it has ended");
}

#[test]
fn renewed_games_are_taken_over_in_place_and_never_over_a_newer_library() {
    let context = egui::Context::default();
    let temp = dat_fixture(&names(3));
    let before = Arc::new(crate::gui_v2::dat_exact_tests::load_library(&temp.db).unwrap());
    audit_and_save(&temp);
    let after = Arc::new(crate::gui_v2::dat_exact_tests::load_library(&temp.db).unwrap());
    let mut app = fixture(&context);
    app.load_job = None;
    app.loaded = true;
    app.library = before.clone();
    let number = app.library_number;
    let open = app.library.games[1].archive.id;
    app.router.current = Route::Game(open);

    assert!(!app.automatic_titles.wanted_for_test(false));
    app.renewing = Some((before.clone(), number));
    app.games_renewed(Some(after.clone()));
    assert!(Arc::ptr_eq(&app.library, &after));
    assert_eq!(app.library_number, number, "the list stays in place");
    // Titles just read are set once, when the check has ended.
    assert!(!app.automatic_titles.wanted_for_test(true));
    assert!(!app.automatic_titles.wanted_for_test(true));
    assert!(app.automatic_titles.wanted_for_test(false));
    assert!(!app.automatic_titles.wanted_for_test(false));
    assert_eq!(app.router.current, Route::Game(open));
    assert!(!app.library_reload_wanted, "nothing is read again");

    // A whole read replaced the library meanwhile: the older answer is dropped.
    app.renewing = Some((after.clone(), number));
    app.library = Arc::new((*after).clone());
    app.library_number += 1;
    let newer = app.library.clone();
    app.games_renewed(Some(before.clone()));
    assert!(Arc::ptr_eq(&app.library, &newer) && !app.library_reload_wanted);

    // The library on screen was changed by something else, or the worker
    // found that more changed: it is read as a whole.
    for answer in [Some(before), None] {
        app.library_reload_wanted = false;
        app.renewing = Some((after.clone(), app.library_number));
        app.games_renewed(answer);
        assert!(Arc::ptr_eq(&app.library, &newer) && app.library_reload_wanted);
    }
}

/// The automatic pass checks one game and only that game is renewed: the
/// library is not read as a whole, and the box of games to check again goes.
#[test]
fn the_box_of_games_to_check_again_follows_a_renewal_too() {
    let context = egui::Context::default();
    let temp = dat_fixture(&names(3));
    let before = Arc::new(crate::gui_v2::dat_exact_tests::load_library(&temp.db).unwrap());
    audit_and_save(&temp);
    let after = Arc::new(crate::gui_v2::dat_exact_tests::load_library(&temp.db).unwrap());
    let mut app = fixture(&context);
    app.load_job = None;
    app.loaded = true;
    app.library = before.clone();
    app.saved_recheck = crate::gui_v2::saved_recheck::tests::listed(1, 0, 0);
    app.renewing = Some((before, app.library_number));
    app.games_renewed(Some(after.clone()));
    assert!(Arc::ptr_eq(&app.library, &after));
    assert!(!app.library_reload_wanted, "nothing is read as a whole");
    assert!(!app.saved_recheck.has_list(), "the old list is gone");
}

/// Results carried over while a renewal is under way: its answer was made
/// without them, so the library is read as a whole all the same.
#[test]
fn results_carried_over_during_a_renewal_end_in_a_whole_read() {
    let context = egui::Context::default();
    let temp = dat_fixture(&names(3));
    let before = Arc::new(crate::gui_v2::dat_exact_tests::load_library(&temp.db).unwrap());
    let answer = Arc::new((*before).clone());
    let mut app = fixture(&context);
    app.loaded = true;
    app.library = before.clone();
    let carried = |app: &mut App| {
        app.auto_identify
            .results_moved_flag()
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let asked = app.take_results_carried_over();
        app.library_reload_due(asked)
    };

    // The whole read starts at once: the renewal's answer is dropped.
    app.load_job = None;
    app.renewing = Some((before.clone(), app.library_number));
    assert!(carried(&mut app));
    app.load_job = Some(99);
    app.games_renewed(Some(answer.clone()));
    assert!(Arc::ptr_eq(&app.library, &before));

    // It cannot start yet: it is still wanted after the answer came.
    app.renewing = Some((before, app.library_number));
    assert!(!carried(&mut app));
    app.games_renewed(Some(answer));
    assert!(app.library_reload_wanted);
    app.load_job = None;
    assert!(app.library_reload_due(false), "read as a whole");
}

/// A read for titles alone is no new reason to check; one that was put off
/// and then wanted for something else as well is.
#[test]
fn a_read_for_titles_hides_no_other_reason() {
    use crate::gui_v2::automatic_titles::RELOAD_REASON;
    let context = egui::Context::default();
    let started = |before: &[&'static str], reasons: &[&'static str]| {
        let mut app = fixture(&context);
        if !before.is_empty() {
            app.load_job = Some(99);
            assert!(!app.reload_library_for(before), "put off");
            assert!(!app.auto_identify.read_is_its_own());
        }
        app.load_job = None;
        assert!(app.reload_library_for(reasons));
        app.auto_identify.read_is_its_own()
    };
    assert!(started(&[], &[RELOAD_REASON]));
    assert!(!started(&[], &[RELOAD_REASON, "new games were listed"]));
    assert!(!started(&[RELOAD_REASON], &["new games were listed"]));
    assert!(!started(&["new games were listed"], &[RELOAD_REASON]));
}
