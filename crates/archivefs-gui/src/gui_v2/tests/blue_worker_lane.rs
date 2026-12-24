//! Night Watch S11-04: Undo and recovery commands do not wait behind every
//! ordinary command queued before them, and a Playing Library preview can be
//! stopped without leaving a partial plan.
use super::*;
use std::sync::atomic::AtomicBool;
use std::sync::{Condvar, Mutex};

type Gate = Arc<(Mutex<bool>, Condvar)>;

fn gate(open: bool) -> Gate {
    Arc::new((Mutex::new(open), Condvar::new()))
}

fn release(gate: &Gate) {
    let (open, signal) = &**gate;
    *open.lock().unwrap() = true;
    signal.notify_all();
}

fn finished_order(backend: &super::backend::Backend, expected: usize) -> Vec<u64> {
    let mut order = Vec::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while order.len() < expected {
        assert!(
            std::time::Instant::now() < deadline,
            "worker stalled: {order:?}"
        );
        if let super::backend::Event::Finished { id, .. } = backend
            .rx
            .recv_timeout(std::time::Duration::from_secs(20))
            .unwrap()
        {
            order.push(id);
        }
    }
    order
}

fn rollback_command() -> super::backend::Command {
    // A rollback with nothing applied refuses without touching anything.
    super::backend::Command::CanonicalOrganisation {
        state: Box::new(crate::rom_organisation_page::RomOrganisationPageState::default()),
        generation: 1,
        kind: super::CanonicalOrganisationJobKind::Rollback,
        cancel: Arc::new(AtomicBool::new(false)),
    }
}

#[test]
fn a_queued_undo_runs_before_ordinary_commands_queued_earlier() {
    let context = egui::Context::default();
    let backend = super::backend::Backend::start(context);
    let blocker = gate(false);
    backend
        .send(1, super::backend::Command::Block(Arc::clone(&blocker)))
        .unwrap();
    // Wait until the blocker is actually running, so the next two are queued.
    loop {
        if let super::backend::Event::Started(1) = backend
            .rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap()
        {
            break;
        }
    }
    backend
        .send(2, super::backend::Command::Block(gate(true)))
        .unwrap();
    backend.send(3, rollback_command()).unwrap();
    release(&blocker);

    assert_eq!(finished_order(&backend, 3), vec![1, 3, 2]);
}

#[test]
fn ordinary_commands_keep_their_order() {
    let context = egui::Context::default();
    let backend = super::backend::Backend::start(context);
    for id in 1..=3 {
        backend
            .send(id, super::backend::Command::Block(gate(true)))
            .unwrap();
    }
    assert_eq!(finished_order(&backend, 3), vec![1, 2, 3]);
}

#[test]
fn recovery_commands_keep_their_own_order() {
    let context = egui::Context::default();
    let backend = super::backend::Backend::start(context);
    let blocker = gate(false);
    backend
        .send(1, super::backend::Command::Block(Arc::clone(&blocker)))
        .unwrap();
    loop {
        if let super::backend::Event::Started(1) = backend
            .rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap()
        {
            break;
        }
    }
    backend.send(2, rollback_command()).unwrap();
    backend.send(3, rollback_command()).unwrap();
    release(&blocker);
    assert_eq!(finished_order(&backend, 3), vec![1, 2, 3]);
}

#[test]
fn a_gone_worker_refuses_the_command_instead_of_queueing_it() {
    let backend = super::backend::Backend::disconnected();
    let error = backend.send(9, rollback_command()).unwrap_err();
    assert!(error.contains("worker is unavailable"), "{error}");
}

#[test]
fn recovery_classification_names_only_undo_and_recovery() {
    use super::backend::Command;
    assert!(rollback_command().is_recovery());
    assert!(
        Command::MissingUndo {
            receipt: "/nowhere".into()
        }
        .is_recovery()
    );
    assert!(
        !Command::Load {
            scan: false,
            cancel: Default::default(),
            resume: None,
        }
        .is_recovery()
    );
    assert!(!Command::LoadRepairHistory.is_recovery());
    assert!(
        !Command::CanonicalOrganisation {
            state: Box::new(crate::rom_organisation_page::RomOrganisationPageState::default()),
            generation: 1,
            kind: super::CanonicalOrganisationJobKind::Preview,
            cancel: Arc::new(AtomicBool::new(false)),
        }
        .is_recovery()
    );
}

#[test]
fn a_cancelled_playing_library_preview_keeps_no_partial_plan() {
    let mut state = crate::playing_library_page::PlayingLibraryPageState::default();
    let cancel = AtomicBool::new(true);
    assert!(!state.preview_cancellable(&cancel));
    assert!(state.plan().is_none());
    assert!(
        state.error().is_none(),
        "a stop is not an error: {:?}",
        state.error()
    );
}

#[test]
fn an_uncancelled_playing_library_preview_still_reports_its_refusal() {
    let mut state = crate::playing_library_page::PlayingLibraryPageState::default();
    assert!(state.preview_cancellable(&AtomicBool::new(false)));
    assert!(state.error().is_some(), "no source folder was chosen");
}

#[test]
fn a_blue_playing_library_preview_is_cancellable_and_other_kinds_are_not() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.backend = Backend::disconnected();
    app.start_playing_library_job(super::PlayingLibraryJobKind::Preview);
    let preview = app
        .activity
        .jobs
        .values()
        .find(|job| job.title == "Planning your playing library")
        .expect("preview queued");
    assert!(
        preview.cancel.is_some(),
        "the preview carries a cancel flag"
    );
    app.playing_library_job = None;
    app.start_playing_library_job(super::PlayingLibraryJobKind::Apply);
    let apply = app
        .activity
        .jobs
        .values()
        .find(|job| job.title == "Building your playing library")
        .expect("apply queued");
    assert!(apply.cancel.is_none(), "apply must run to its safe end");
}

fn list_request(library: &Arc<Library>, generation: u64) -> super::backend::Command {
    super::backend::Command::Filter {
        library: Arc::clone(library),
        filter: Filter::default(),
        generation,
    }
}

/// The game list's first answer never waits behind background work: with a
/// long command running on the queue, the list is still sorted and answered
/// (on a large library it used to stay on "Updating results…" for seconds
/// after the library itself had loaded).
#[test]
fn the_game_list_is_answered_while_a_long_command_runs() {
    let context = egui::Context::default();
    let backend = super::backend::Backend::start(context);
    let blocker = gate(false);
    backend
        .send(1, super::backend::Command::Block(Arc::clone(&blocker)))
        .unwrap();
    loop {
        if let super::backend::Event::Started(1) = backend
            .rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap()
        {
            break;
        }
    }
    let library = Arc::new(Library::new(vec![
        archive(1, "Beta", Some("NES")),
        archive(2, "Alpha", Some("NES")),
    ]));
    backend.send(2, list_request(&library, 7)).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let indices = loop {
        assert!(std::time::Instant::now() < deadline, "no list answer");
        if let super::backend::Event::Finished {
            id: 2,
            outcome:
                Ok(super::backend::Payload::Filter {
                    indices,
                    generation,
                }),
        } = backend
            .rx
            .recv_timeout(std::time::Duration::from_secs(20))
            .unwrap()
        {
            assert_eq!(generation, 7);
            break indices;
        }
    };
    // The same list, in the same order, as the queue would have given.
    assert_eq!(indices, library.filter(&Filter::default()));
    release(&blocker);
    assert_eq!(finished_order(&backend, 1), vec![1]);
}

/// Every list request is answered exactly once, with its own generation, so
/// the window's waiting state always ends and an older answer can never be
/// shown over a newer one (the window keeps only its newest generation).
#[test]
fn every_list_request_gets_one_answer_with_its_own_generation() {
    let context = egui::Context::default();
    let backend = super::backend::Backend::start(context);
    let library = Arc::new(Library::new(vec![archive(1, "Alpha", Some("NES"))]));
    for generation in 1..=20u64 {
        backend
            .send(100 + generation, list_request(&library, generation))
            .unwrap();
    }
    let mut answered = std::collections::BTreeMap::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while answered.len() < 20 {
        assert!(std::time::Instant::now() < deadline, "{answered:?}");
        if let super::backend::Event::Finished {
            id,
            outcome: Ok(super::backend::Payload::Filter { generation, .. }),
        } = backend
            .rx
            .recv_timeout(std::time::Duration::from_secs(20))
            .unwrap()
        {
            assert!(answered.insert(id, generation).is_none(), "answered twice");
        }
    }
    assert!(
        answered
            .iter()
            .all(|(id, generation)| *id == 100 + generation)
    );
    // The newest is always worked out in full.
    assert!(answered.contains_key(&120));
}

/// A list request that cannot be sent leaves no list waiting for ever: the
/// waiting state ends at once and the notice says why.
#[test]
fn a_list_request_that_cannot_start_does_not_leave_the_list_waiting() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.backend = super::backend::Backend::disconnected();
    app.loaded = true;
    app.filter_inflight = false;
    app.filter_dirty = Some(std::time::Instant::now() - std::time::Duration::from_secs(1));
    app.poll(&context);
    assert!(app.filter_dirty.is_none(), "the request was tried");
    assert!(!app.filter_inflight, "nothing will answer it");
    assert!(app.notice.is_some());
}

/// The Setup check only reads (settings, emulators, catalogues) and took 7 s
/// on a large first start; it runs beside the queue, so loading the library
/// (and with it the first games) never waits for it. Loading, the list and
/// every change still go through the queue in their order.
#[test]
fn the_setup_check_runs_beside_the_queue_and_the_library_load_does_not() {
    use super::backend::Command;
    assert!(Command::EnvironmentCheck.runs_beside_queue());
    let saves = Command::PersistentStateInventory {
        roots: Vec::new(),
        snes9x_keys: Vec::new(),
        queued_at: std::time::Instant::now(),
        library_stamp: 1,
        change_epoch: 0,
        cancel: Arc::new(AtomicBool::new(false)),
        games: Vec::new(),
        titles: Default::default(),
        generation: 1,
    };
    assert!(
        saves.runs_beside_queue(),
        "the Save Centre check never waits for a load"
    );
    let load = Command::Load {
        scan: false,
        cancel: Arc::new(AtomicBool::new(false)),
        resume: None,
    };
    assert!(!load.runs_beside_queue());
    assert!(!Command::Restore.runs_beside_queue());
    // The part that opens the library database stays on the queue.
    assert!(!Command::DatabaseFacts.runs_beside_queue());
    assert!(!rollback_command().runs_beside_queue());
}

/// Two Setup checks can now overlap (a refresh while the start-up one still
/// runs): an older answer arriving after a newer check started never
/// replaces what the newer one will show, and the newer one is still awaited.
#[test]
fn an_older_setup_check_never_replaces_a_newer_one() {
    use super::backend::{Backend, Event, Payload};
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let (requests, _seen) = std::sync::mpsc::channel();
    let (answers, events) = std::sync::mpsc::channel();
    app.backend = Backend::with_channels(requests, events);
    app.environment = None;
    app.environment_job = Some(5);
    let old = super::blue_home_library::snapshot_with_sources();
    answers
        .send(Event::Finished {
            id: 4,
            outcome: Ok(Payload::Environment(old.clone())),
        })
        .unwrap();
    app.poll(&context);
    assert!(app.environment.is_none(), "the older picture is not shown");
    assert_eq!(app.environment_job, Some(5), "the newer check is awaited");
    answers
        .send(Event::Finished {
            id: 5,
            outcome: Ok(Payload::Environment(old)),
        })
        .unwrap();
    app.poll(&context);
    assert!(app.environment.is_some());
    assert_eq!(app.environment_job, None);
    // The older one, finishing only now, still does not replace it.
    let mut late = super::blue_home_library::snapshot_with_sources();
    late.source_count = 99;
    answers
        .send(Event::Finished {
            id: 4,
            outcome: Ok(Payload::Environment(late)),
        })
        .unwrap();
    app.poll(&context);
    assert_ne!(app.environment.as_ref().unwrap().source_count, 99);
}

/// The Setup check no longer opens the library database. When its answer
/// arrives, the database part is asked for on the queue (after any load,
/// upgrade, repair or restore queued before it), and its answer completes
/// what Setup shows.
#[test]
fn the_database_part_of_the_setup_check_follows_on_the_queue() {
    use super::backend::{Backend, Command, Event, Payload};
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let (requests, seen) = std::sync::mpsc::channel();
    let (answers, events) = std::sync::mpsc::channel();
    app.backend = Backend::with_channels(requests, events);
    app.environment = None;
    app.environment_job = Some(5);
    let mut snapshot = super::blue_home_library::snapshot_with_sources();
    snapshot.database_schema = None;
    snapshot.database_error = None;
    snapshot.database_upgrade_required = false;
    answers
        .send(Event::Finished {
            id: 5,
            outcome: Ok(Payload::Environment(snapshot)),
        })
        .unwrap();
    app.poll(&context);
    let asked: Vec<_> = seen.try_iter().map(|(_, command)| command).collect();
    assert!(
        asked
            .iter()
            .any(|command| matches!(command, Command::DatabaseFacts)),
        "the database part is asked for"
    );
    assert!(!Command::DatabaseFacts.runs_beside_queue());
    answers
        .send(Event::Finished {
            id: 0,
            outcome: Ok(Payload::DatabaseFacts(
                crate::gui_v2::environment::DatabaseFacts {
                    schema: Some(3),
                    error: None,
                    upgrade_required: true,
                },
            )),
        })
        .unwrap();
    app.poll(&context);
    let shown = app.environment.as_ref().unwrap();
    assert_eq!(shown.database_schema, Some(3));
    assert!(shown.database_upgrade_required);
}

/// The library load gives the start-up catalogue check only a short wait;
/// a verdict it saves later still reaches the library: it is read again.
#[test]
fn a_catalogue_verdict_saved_after_the_load_reads_the_library_again() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    // Connected, so a load that starts is really sent.
    let (requests, _seen) = std::sync::mpsc::channel();
    let (_answers, events) = std::sync::mpsc::channel();
    app.backend = super::backend::Backend::with_channels(requests, events);
    app.load_job = None;
    app.catalogue_verdicts_seen = 0;
    crate::dat_catalogue_picker::set_startup_verdicts_generation_for_test(Some(0));
    later_verdicts_step(&mut app);
    assert!(app.load_job.is_none(), "nothing changed, nothing is read");
    crate::dat_catalogue_picker::set_startup_verdicts_generation_for_test(Some(1));
    later_verdicts_step(&mut app);
    crate::dat_catalogue_picker::set_startup_verdicts_generation_for_test(None);
    assert!(app.load_job.is_some(), "the library is read again");
    assert_eq!(app.catalogue_verdicts_seen, 1);
}

/// A later Setup check does not blank what is known about the database
/// while its database part is still on the queue.
#[test]
fn a_later_setup_check_keeps_the_known_database_facts_until_they_are_read_again() {
    use super::backend::{Backend, Event, Payload};
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let (requests, _seen) = std::sync::mpsc::channel();
    let (answers, events) = std::sync::mpsc::channel();
    app.backend = Backend::with_channels(requests, events);
    let mut known = super::blue_home_library::snapshot_with_sources();
    known.database_schema = Some(31);
    known.database_upgrade_required = true;
    app.environment = Some(known);
    app.environment_job = Some(9);
    let mut fresh = super::blue_home_library::snapshot_with_sources();
    fresh.database_schema = None;
    fresh.database_upgrade_required = false;
    answers
        .send(Event::Finished {
            id: 9,
            outcome: Ok(Payload::Environment(fresh)),
        })
        .unwrap();
    app.poll(&context);
    let shown = app.environment.as_ref().unwrap();
    assert_eq!(shown.database_schema, Some(31));
    assert!(shown.database_upgrade_required);
}

fn fresh_snapshot() -> crate::gui_v2::environment::EnvironmentSnapshot {
    let mut fresh = super::blue_home_library::snapshot_with_sources();
    fresh.config_present = false;
    fresh.database_present = false;
    fresh.source_count = 0;
    fresh.identification_data_count = 0;
    fresh.legacy_config_present = false;
    fresh.legacy_data_present = false;
    assert!(fresh.is_fresh());
    fresh
}

fn library_then_setup(app: &mut App, context: &egui::Context, click_between: bool) {
    use super::backend::{Backend, Event, Payload};
    let (requests, _seen) = std::sync::mpsc::channel();
    let (answers, events) = std::sync::mpsc::channel();
    app.backend = Backend::with_channels(requests, events);
    app.interacted = false;
    app.welcome_dismissed = false;
    app.router.current = Route::Section(Section::Home);
    app.load_job = Some(12);
    app.environment = None;
    app.environment_job = Some(13);
    // On a new computer the empty library now answers before Setup does.
    answers
        .send(Event::Finished {
            id: 12,
            outcome: Ok(Payload::Library(Arc::new(Library::new(Vec::new())))),
        })
        .unwrap();
    app.poll(context);
    if click_between {
        app.change_filter();
    }
    answers
        .send(Event::Finished {
            id: 13,
            outcome: Ok(Payload::Environment(fresh_snapshot())),
        })
        .unwrap();
    app.poll(context);
}

/// Loading the library is not the person doing anything: on a new computer
/// the welcome (Setup) still opens when the empty library answered first.
/// A real choice in between keeps the person where they are.
#[test]
fn a_new_computer_still_opens_setup_when_the_empty_library_answers_first() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    library_then_setup(&mut app, &context, false);
    assert_eq!(app.router.current, Route::Section(Section::Setup));
    let mut app = fixture(&context);
    library_then_setup(&mut app, &context, true);
    assert_eq!(app.router.current, Route::Section(Section::Home));
}

/// The list runs on its own lane: another command's failure does not end
/// its wait (the page would say no games match), only its own does.
#[test]
fn only_the_lists_own_failure_ends_its_wait() {
    use super::backend::{Backend, Event, LIST_REQUEST_ID};
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let (requests, _seen) = std::sync::mpsc::channel();
    let (answers, events) = std::sync::mpsc::channel();
    app.backend = Backend::with_channels(requests, events);
    app.filter_inflight = true;
    answers
        .send(Event::Finished {
            id: 0,
            outcome: Err("something else failed".into()),
        })
        .unwrap();
    app.poll(&context);
    assert!(app.filter_inflight, "still waiting for its own answer");
    answers
        .send(Event::Finished {
            id: LIST_REQUEST_ID,
            outcome: Err("the list failed".into()),
        })
        .unwrap();
    app.poll(&context);
    assert!(!app.filter_inflight);
}

/// The start-up check finished within the load's short wait: the library
/// already has its verdicts, so it is not read a second time.
#[test]
fn verdicts_the_load_already_had_do_not_read_the_library_again() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    // Connected, so a load that starts is really sent.
    let (requests, _seen) = std::sync::mpsc::channel();
    let (_answers, events) = std::sync::mpsc::channel();
    app.backend = super::backend::Backend::with_channels(requests, events);
    app.catalogue_verdicts_seen = 0;
    crate::dat_catalogue_picker::set_startup_verdicts_generation_for_test(Some(1));
    let mut library = (*app.library).clone();
    library.catalogue_verdicts = 1;
    app.load_job = Some(5);
    app.library_loaded(5, Arc::new(library));
    app.load_job = None;
    later_verdicts_step(&mut app);
    crate::dat_catalogue_picker::set_startup_verdicts_generation_for_test(None);
    assert!(app.load_job.is_none(), "one load, not two");
}

/// A later verdict waits while a review a fresh library would throw away is
/// open, and reads the library once it is closed.
#[test]
fn a_later_verdict_waits_until_the_open_review_is_closed() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    // Connected, so a load that starts is really sent.
    let (requests, _seen) = std::sync::mpsc::channel();
    let (_answers, events) = std::sync::mpsc::channel();
    app.backend = super::backend::Backend::with_channels(requests, events);
    app.load_job = None;
    app.catalogue_verdicts_seen = 0;
    app.duplicate_report = Some(Default::default());
    crate::dat_catalogue_picker::set_startup_verdicts_generation_for_test(Some(1));
    later_verdicts_step(&mut app);
    assert!(app.load_job.is_none(), "the review stays as it is");
    assert!(app.duplicate_report.is_some());
    app.duplicate_report = None;
    later_verdicts_step(&mut app);
    crate::dat_catalogue_picker::set_startup_verdicts_generation_for_test(None);
    assert!(app.load_job.is_some(), "read once the review is closed");
}

/// After a reload nobody asked for, the shelf keeps its place when the same
/// games are listed, and starts at the top when the list is different.
#[test]
fn a_quiet_reload_keeps_the_shelf_where_it_was_when_the_games_are_the_same() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.backend = super::backend::Backend::disconnected();
    let games = |count: i64| {
        Library::new(
            (1..=count)
                .map(|id| archive(id, &format!("Game {id}"), Some("nes")))
                .collect(),
        )
    };
    crate::dat_catalogue_picker::set_startup_verdicts_generation_for_test(Some(0));
    app.library = Arc::new(games(3));
    app.router.current = Route::BrowsePlay;
    let _ = frame(&context, &mut app, [1280.0, 900.0]);
    crate::dat_catalogue_picker::set_startup_verdicts_generation_for_test(None);
    assert!(
        !app.browse_play.reset_scroll_pending(),
        "the shelf was drawn"
    );
    // The same games, read again.
    let same = games(3);
    app.quiet_reload = true;
    app.load_job = Some(5);
    app.library_loaded(5, Arc::new(same));
    let _ = app.browse_play_indices();
    assert!(!app.browse_play.reset_scroll_pending(), "the place is kept");
    // A list that changed.
    let fewer = games(2);
    app.quiet_reload = true;
    app.load_job = Some(6);
    app.library_loaded(6, Arc::new(fewer));
    let _ = app.browse_play_indices();
    assert!(
        app.browse_play.reset_scroll_pending(),
        "a different list starts at the top"
    );
}

/// The part of a frame (`App::ui`, which tests cannot call without an
/// `eframe::Frame`) that takes a later catalogue verdict and starts the load.
/// `frame` draws through `App::show` and never reaches it.
fn later_verdicts_step(app: &mut App) {
    let wanted = app.take_later_catalogue_verdicts();
    if app.library_reload_due(wanted) {
        app.load(false);
    }
}

fn started(backend: &super::backend::Backend, wanted: u64) {
    loop {
        if let super::backend::Event::Started(id) = backend
            .rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap()
            && id == wanted
        {
            return;
        }
    }
}

fn summary() -> super::backend::Command {
    super::backend::Command::BuildProblemSummary {
        library: Default::default(),
        duplicates: None,
    }
}

fn page_read(open: bool) -> super::backend::Command {
    super::backend::Command::PageBlock(gate(open))
}

/// A scan holds the ordinary commands for minutes; the page being looked at
/// is read meanwhile.
#[test]
fn a_page_is_read_while_a_long_job_runs() {
    let backend = super::backend::Backend::start(egui::Context::default());
    let scan = gate(false);
    backend
        .send(1, super::backend::Command::Block(Arc::clone(&scan)))
        .unwrap();
    started(&backend, 1);
    backend.send(2, page_read(true)).unwrap();
    backend.send(3, summary()).unwrap();
    assert_eq!(finished_order(&backend, 2), vec![2, 3]);
    release(&scan);
    assert_eq!(finished_order(&backend, 1), vec![1]);
}

/// One reader; what a person waits for goes before a count of the whole
/// library that was asked for earlier.
#[test]
fn page_reads_run_one_at_a_time_and_the_whole_library_comes_last() {
    let backend = super::backend::Backend::start(egui::Context::default());
    let reading = gate(false);
    backend
        .send(1, super::backend::Command::PageBlock(Arc::clone(&reading)))
        .unwrap();
    started(&backend, 1);
    backend.send(2, summary()).unwrap();
    backend.send(3, page_read(true)).unwrap();
    // The ordinary commands go on beside it.
    backend
        .send(4, super::backend::Command::Block(gate(true)))
        .unwrap();
    assert_eq!(finished_order(&backend, 1), vec![4]);
    release(&reading);
    assert_eq!(finished_order(&backend, 3), vec![1, 3, 2]);
}

/// The details of a game left again before they were read are not read.
#[test]
fn a_game_left_again_gives_up_its_place() {
    own_library_database();
    let backend = super::backend::Backend::start(egui::Context::default());
    let reading = gate(false);
    backend
        .send(1, super::backend::Command::PageBlock(Arc::clone(&reading)))
        .unwrap();
    started(&backend, 1);
    let details = |id| super::backend::Command::Detail {
        game: Box::new(Library::new(vec![archive(id, "Game", Some("nes"))]).games[0].clone()),
        generation: 1,
    };
    backend.send(2, details(2)).unwrap();
    backend.send(3, details(3)).unwrap();
    release(&reading);
    assert_eq!(finished_order(&backend, 2), vec![1, 3]);
    backend.send(4, page_read(true)).unwrap();
    assert_eq!(finished_order(&backend, 1), vec![4]);
}

#[test]
fn only_reads_run_beside_a_change_to_the_library() {
    use super::backend::Command;
    use super::{confirmed_folders_page as systems, library_folders_page as folders};
    let system = |action| Command::FolderSystems { action };
    let folder = |action| Command::LibraryFolders { action };
    for read in [
        summary(),
        Command::LoadIdentityKnowledge { archive_id: 1 },
        system(systems::FolderAction::Load),
        system(systems::FolderAction::Review("/a".into(), "SNES".into())),
        system(systems::FolderAction::Effect("/a".into(), "SNES".into())),
        folder(folders::FolderAction::Load),
    ] {
        assert!(read.is_page_read(), "{}", read.label());
    }
    for change in [
        rollback_command(),
        Command::Load {
            scan: false,
            cancel: Default::default(),
            resume: None,
        },
        Command::AssignSystem {
            archive_id: 1,
            archive_path: "/a".into(),
            platform: "SNES".into(),
        },
        system(systems::FolderAction::Confirm(Vec::new())),
        system(systems::FolderAction::Undo(Vec::new())),
        system(systems::FolderAction::ChooseKind(Vec::new(), "SNES".into())),
        system(systems::FolderAction::UndoChoice(Vec::new(), String::new())),
        folder(folders::FolderAction::Rescan(Vec::new())),
        folder(folders::FolderAction::Add("/a".into())),
    ] {
        assert!(!change.is_page_read(), "{}", change.label());
        assert!(change.read_again().is_none(), "{}", change.label());
    }
}

/// A page read sees what was saved whole, never what is being written; and
/// while the database is held it tries again instead of failing.
#[test]
fn a_page_read_beside_a_write_sees_only_what_was_saved() {
    use super::backend::{Backend, Command, Event};
    let database = own_library_database();
    let backend = Backend::start(egui::Context::default());
    let read = |id| {
        let command = Command::LoadIdentityKnowledge { archive_id: 1 };
        backend.send(id, command).unwrap();
    };
    let answer = |wanted: u64| loop {
        let event = backend
            .rx
            .recv_timeout(std::time::Duration::from_secs(60))
            .unwrap();
        if let Event::Finished { id, outcome } = event {
            assert_eq!(id, wanted);
            return outcome.map(|_| ());
        }
    };
    let writer = rusqlite::Connection::open(&database).unwrap();
    // Every read refuses a library of this version, so an answer shows that
    // it did not see the change.
    writer
        .execute_batch("BEGIN IMMEDIATE; PRAGMA user_version = 99999;")
        .unwrap();
    read(1);
    assert_eq!(answer(1), Ok(()));
    writer.execute_batch("ROLLBACK; BEGIN EXCLUSIVE;").unwrap();
    read(2);
    // Longer than one try waits for the database.
    std::thread::sleep(std::time::Duration::from_secs(6));
    assert!(
        !backend
            .rx
            .try_iter()
            .any(|event| matches!(event, Event::Finished { .. })),
        "still loading, not failed"
    );
    writer
        .execute_batch("PRAGMA user_version = 99999; COMMIT;")
        .unwrap();
    assert!(answer(2).is_err(), "read after the change was saved");
}

/// What was read of a library before another took its place is not shown,
/// and another command that fails says nothing about it.
#[test]
fn a_game_read_for_the_library_before_is_read_again() {
    use super::backend::{Backend, Command, Event, Payload};
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let (requests, taken) = std::sync::mpsc::channel();
    let (answers, events) = std::sync::mpsc::channel();
    app.backend = Backend::with_channels(requests, events);
    app.library = Arc::new(Library::new(vec![
        archive(1, "One", Some("nes")),
        archive(2, "Two", Some("nes")),
    ]));
    app.router.current = Route::Game(1);
    app.detail = None;
    let asked = |app: &mut App| {
        app.poll(&context);
        taken.try_iter().find_map(|(id, command)| match command {
            Command::Detail { game, generation } => Some((id, game.archive.id, generation)),
            _ => None,
        })
    };
    let answered = |(id, game, generation): (u64, i64, u64)| {
        let detail = Detail {
            game,
            ..Default::default()
        };
        answers
            .send(Event::Finished {
                id,
                outcome: Ok(Payload::Detail { detail, generation }),
            })
            .unwrap();
    };
    let first = asked(&mut app).expect("the game is read");
    answers
        .send(Event::Finished {
            id: first.0 + 1000,
            outcome: Err("refused".into()),
        })
        .unwrap();
    assert!(asked(&mut app).is_none(), "still on its way");
    assert_eq!((app.detail_pending, app.detail_failed), (Some(1), None));

    let same = Arc::clone(&app.library);
    app.replace_library(same);
    answered(first);
    let second = asked(&mut app).expect("it is read again");
    assert!(app.detail.is_none());
    answered(second);
    assert!(asked(&mut app).is_none());
    assert_eq!(app.detail.as_ref().map(|detail| detail.game), Some(1));

    // One that failed for the library before is not said to have failed.
    app.detail = None;
    let before = asked(&mut app).unwrap();
    let same = Arc::clone(&app.library);
    app.replace_library(same);
    answers
        .send(Event::Finished {
            id: before.0,
            outcome: Err("could not be read".into()),
        })
        .unwrap();
    let again = asked(&mut app).expect("it is read again");
    assert_eq!(app.detail_failed, None);
    answered(again);
    assert!(asked(&mut app).is_none());

    // Another game is read at once, without waiting for the one just left.
    app.detail = None;
    let left = asked(&mut app).unwrap();
    app.router.current = Route::Game(2);
    let next = asked(&mut app).expect("the game now open");
    assert_eq!(next.1, 2);
    answers
        .send(Event::Finished {
            id: left.0,
            outcome: Err("could not be read".into()),
        })
        .unwrap();
    assert!(asked(&mut app).is_none());
    assert_eq!((app.detail_pending, app.detail_failed), (Some(2), None));
    assert!(app.notice.is_none());
}

/// A failed read of what is recorded is said once and read again only when
/// asked; a new library starts afresh.
#[test]
fn review_identity_stops_after_a_failure_and_starts_afresh_for_a_new_library() {
    use super::backend::{Backend, Command, Event, Payload};
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let (requests, taken) = std::sync::mpsc::channel();
    let (answers, events) = std::sync::mpsc::channel();
    app.backend = Backend::with_channels(requests, events);
    app.library = Arc::new(Library::new(vec![archive(1, "One", Some("nes"))]));
    app.router.current = Route::ReviewIdentity(1);
    let asked = |app: &mut App| {
        app.poll(&context);
        let _ = frame(&context, app, [1280.0, 900.0]);
        taken.try_iter().find_map(|(id, command)| {
            matches!(command, Command::LoadIdentityKnowledge { .. }).then_some(id)
        })
    };
    let fails = |id| {
        let outcome = Err("could not be read".into());
        answers.send(Event::Finished { id, outcome }).unwrap();
    };
    let first = asked(&mut app).expect("it is read");
    fails(first);
    assert_eq!(asked(&mut app), None, "not asked again by itself");
    assert_eq!(app.review.knowledge_failed, Some(1));
    // "Try again".
    app.review.knowledge_failed = None;
    let second = asked(&mut app).expect("read again when asked");
    // Another library arrives before the answer about the old one.
    let same = Arc::clone(&app.library);
    app.replace_library(same);
    let old = Payload::IdentityKnowledge {
        archive_id: 1,
        knowledge: None,
    };
    answers
        .send(Event::Finished {
            id: second,
            outcome: Ok(old),
        })
        .unwrap();
    assert!(asked(&mut app).is_some_and(|third| third != second));
    assert_eq!(app.review.knowledge_for, None);
}

/// ORACLE 2026-12-23, point 1: the Save Centre check runs beside the queue,
/// so a restore, Undo or copy can run at the same time. A check that began
/// before such a change is stopped and never shown (nor kept): the change
/// number goes up when the change starts and again when it ends. No check
/// starts while it runs, and the list is checked again once after it.
#[test]
fn a_save_check_from_before_a_restore_is_never_taken_as_the_state_after_it() {
    use std::sync::atomic::Ordering;
    let mut saves = saves_states::SavesStatesState::default();
    // A check is running, asked under change number 0.
    let cancel = Arc::new(AtomicBool::new(false));
    saves.cancel = Some(cancel.clone());
    saves.started_epoch = Some(saves.change_epoch);
    let asked = saves.change_epoch;
    assert!(saves.accepts_check(saves.generation, asked));

    saves.change_started(41);
    assert!(
        cancel.load(Ordering::Relaxed),
        "the running check stops early"
    );
    assert!(!saves.accepts_check(saves.generation, asked));
    assert!(!saves.wants_recheck(), "no check while the restore runs");
    // A check asked during the restore would not be shown either.
    assert!(!saves.accepts_check(saves.generation, saves.change_epoch));

    saves.change_finished(41);
    assert!(
        !saves.accepts_check(saves.generation, asked),
        "still from before"
    );
    assert!(
        saves.recheck_after_change,
        "the list shown is marked as from before"
    );
    assert!(
        saves.wants_recheck(),
        "checked again once the restore ended"
    );
    // The new check starts: it is the one that counts, and only once.
    saves.started_epoch = Some(saves.change_epoch);
    assert!(
        !saves.wants_recheck(),
        "a failing check is not retried every frame"
    );
    assert!(saves.accepts_check(saves.generation, saves.change_epoch));
    // It is shown: the list is no longer from before the restore.
    saves.fresh_list_shown();
    assert!(!saves.showing_past_list());

    // A copy or a remembered choice: checks go on while it runs; when it
    // ends the running check is dropped and the list checked again quietly.
    saves.started_epoch = Some(saves.change_epoch);
    saves.quiet_change_started(52);
    assert!(saves.accepts_check(saves.generation, saves.change_epoch));
    let before_copy = saves.change_epoch;
    saves.change_finished(52);
    assert!(!saves.accepts_check(saves.generation, before_copy));
    assert!(saves.wants_recheck());
    assert!(!saves.showing_past_list(), "buttons stay for a copy (R5)");
    saves.fresh_list_shown();
    assert!(!saves.recheck_quietly);
    // A finished command that was not a save change moves nothing.
    let epoch = saves.change_epoch;
    saves.change_finished(99);
    assert_eq!(saves.change_epoch, epoch);
}

/// Point 2: a newer check (refresh, another library) supersedes the running
/// one: it stops at its next step and its result is dropped.
#[test]
fn a_superseded_save_check_stops_and_is_not_shown() {
    use std::sync::atomic::Ordering;
    let mut saves = saves_states::SavesStatesState::default();
    let cancel = Arc::new(AtomicBool::new(false));
    saves.cancel = Some(cancel.clone());
    let asked = saves.change_epoch;
    saves.supersede_running_check();
    assert!(cancel.load(Ordering::Relaxed));
    assert!(saves.cancel.is_none());
    assert!(!saves.accepts_check(saves.generation, asked));
}

/// Reading saves changes nothing; restoring, Undo and deleting do.
#[test]
fn only_commands_that_change_saves_hold_up_the_save_check() {
    use super::backend::Command;
    use super::backend::SaveChange;
    use super::xbox_saves::Job as Xbox;
    assert_eq!(Command::EnvironmentCheck.save_change(), SaveChange::None);
    assert_eq!(Command::DatabaseFacts.save_change(), SaveChange::None);
    // Reading an Xbox drive, or listing its backups, changes nothing (B3).
    assert_eq!(
        Command::XboxSaves(Box::new(Xbox::Read)).save_change(),
        SaveChange::None
    );
    // A card's restore records are only read (B3).
    let records = Command::CardRestore(Box::new(card_restore::Job::Panel(
        card_restore::panel::PanelJob::Records {
            journal_dir: std::path::PathBuf::from("/journal"),
        },
    )));
    assert_eq!(records.save_change(), SaveChange::None);
    // Recovering an interrupted card restore writes the card.
    let recover = Command::CardRestore(Box::new(card_restore::Job::Panel(
        card_restore::panel::PanelJob::Recover {
            journal_dir: std::path::PathBuf::from("/journal"),
        },
    )));
    assert_eq!(recover.save_change(), SaveChange::WhileRunning);
}

/// A read started from Game Details that fails marks the game it was for, not
/// the page open by then, and "Read again" starts exactly one new read.
#[test]
fn a_failed_read_started_from_game_details_marks_its_own_game_and_reads_again_once() {
    use super::backend::{Backend, Command, Event};
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let (requests, taken) = std::sync::mpsc::channel();
    let (answers, events) = std::sync::mpsc::channel();
    app.backend = Backend::with_channels(requests, events);
    app.library = Arc::new(Library::new(vec![
        archive(1, "One", Some("nes")),
        archive(2, "Two", Some("nes")),
    ]));
    let reads = |app: &mut App| {
        app.poll(&context);
        taken
            .try_iter()
            .filter_map(|(id, command)| {
                matches!(command, Command::LoadIdentityKnowledge { .. }).then_some(id)
            })
            .collect::<Vec<_>>()
    };
    // Game Details asks for game 1; the person moves on to game 2's page.
    app.ensure_identity_knowledge(1);
    app.router.current = Route::ReviewIdentity(2);
    let first = reads(&mut app);
    assert_eq!(first.len(), 1);
    answers
        .send(Event::Finished {
            id: first[0],
            outcome: Err("could not be read".into()),
        })
        .unwrap();
    app.poll(&context);
    assert_eq!(app.review.knowledge_failed, Some(1));
    // Not asked again by itself.
    app.ensure_identity_knowledge(1);
    assert!(reads(&mut app).is_empty());
    // "Read again": exactly one new read, however often it is pressed.
    app.read_identity_again(1);
    app.read_identity_again(1);
    assert_eq!(reads(&mut app).len(), 1);
    assert_eq!(app.review.knowledge_failed, None);
}

/// Review C N1: a remembered choice (A) is written whole from what the page
/// holds. A check that read the choices before A must not be taken over
/// while A is written, or the next choice (B) would write the file without
/// A. Checks still run meanwhile (a choice never holds them up, R3/R5).
#[test]
fn a_check_from_before_a_remembered_choice_is_not_taken_over_while_it_is_written() {
    let mut saves = saves_states::SavesStatesState::default();
    saves.started_epoch = Some(saves.change_epoch);
    let asked = saves.change_epoch;
    // Choice A is being written; the old check arrives.
    saves.choices_write_started(61);
    assert!(
        !saves.accepts_check(saves.generation, asked),
        "old choices never replace A"
    );
    assert!(!saves.showing_past_list(), "the list keeps its buttons");
    // A finishes: the old check is still from before, and a new one is due.
    saves.change_finished(61);
    assert!(!saves.accepts_check(saves.generation, asked));
    assert!(saves.wants_recheck());
    // The new check (it read A) is taken over; choice B then starts from it.
    saves.started_epoch = Some(saves.change_epoch);
    assert!(saves.accepts_check(saves.generation, saves.change_epoch));
    assert_eq!(
        super::backend::Command::SaveTracking(save_tracking::Job::RememberStateChoices(
            Default::default()
        ))
        .save_change(),
        super::backend::SaveChange::WritesChoices
    );
}
