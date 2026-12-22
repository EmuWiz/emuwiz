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
