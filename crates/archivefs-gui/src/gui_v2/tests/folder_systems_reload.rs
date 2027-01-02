//! Detect Systems: a library change that arrives while its folders are being
//! read is read again afterwards, never lost.
use super::*;

fn nothing_found() -> confirmed_folders_page::FolderSystems {
    confirmed_folders_page::FolderSystems {
        rules: Vec::new(),
        candidates: Vec::new(),
        note: None,
        reasons: Vec::new(),
        links: Vec::new(),
        review: None,
        stopped_part_way: None,
        unsystemed: Default::default(),
        choices: Vec::new(),
        names_undoable: 0,
        effect: None,
    }
}

#[test]
fn a_library_change_during_a_folder_read_is_read_again_when_it_ends() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    // A read is running and the library changes meanwhile.
    app.folder_systems.job = Some(1);
    app.folder_systems.library_changed_during_read = true;
    app.finish_folder_systems(Ok(nothing_found()));
    assert!(
        !app.folder_systems.loaded,
        "the answer predates the library change: it must be read again"
    );
    assert!(!app.folder_systems.library_changed_during_read);
    // An undisturbed read is final.
    app.folder_systems.job = Some(2);
    app.finish_folder_systems(Ok(nothing_found()));
    assert!(app.folder_systems.loaded);
}

#[test]
fn a_refused_library_load_keeps_the_reload_request_and_the_next_one_runs_once() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    // Another load is running: the request (a scan finished) is kept.
    app.load_job = Some(7);
    assert!(!app.library_reload_due(true));
    assert!(app.library_reload_wanted, "the request must not be used up");
    assert!(
        !app.library_reload_due(false),
        "still refused while it runs"
    );
    assert!(app.library_reload_wanted);
    // The next possible moment: it runs, exactly once.
    app.load_job = None;
    assert!(app.library_reload_due(false));
    assert!(!app.library_reload_due(false), "one reload per request");
    assert!(!app.library_reload_wanted);
}

#[test]
fn a_library_that_arrives_during_a_folder_read_goes_through_the_event_path() {
    use super::backend::{Backend, Event, Payload};
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let (requests, _seen) = std::sync::mpsc::channel();
    let (answers, events) = std::sync::mpsc::channel();
    app.backend = Backend::with_channels(requests, events);
    // A read of the folders is running when a scan's new library arrives.
    app.folder_systems.job = Some(11);
    app.load_job = Some(12);
    answers
        .send(Event::Finished {
            id: 12,
            outcome: Ok(Payload::Library(std::sync::Arc::new(Library::new(
                Vec::new(),
            )))),
        })
        .unwrap();
    // The one place the backend's answers are taken (the page frame calls it
    // on routes that draw the shell).
    app.poll(&context);
    assert!(
        app.folder_systems.library_changed_during_read,
        "the arriving library must be remembered, not set by hand"
    );
    app.finish_folder_systems(Ok(nothing_found()));
    assert!(!app.folder_systems.loaded, "it is read again");
}

/// A reading that failed and went well later takes its own message away; any
/// other message stays until it is dismissed.
#[test]
fn a_could_not_finish_message_goes_when_the_same_reading_succeeds() {
    use super::backend::{Backend, Event, Payload};
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let (requests, _seen) = std::sync::mpsc::channel();
    let (answers, events) = std::sync::mpsc::channel();
    app.backend = Backend::with_channels(requests, events);
    let shown = |app: &App| {
        app.notice
            .as_ref()
            .map(|notice| notice.message.clone())
            .unwrap_or_default()
    };
    let library = || Payload::Library(Arc::new(Library::new(Vec::new())));
    for load in [true, false] {
        let title = if load {
            "Loading your library"
        } else {
            "Reading folder systems"
        };
        let run = |app: &mut App, outcome: Result<Payload, String>| {
            let id = app.activity.queue(title, Route::FolderSystems, false);
            app.activity.start(id);
            if load {
                app.load_job = Some(id);
            } else {
                app.folder_systems.job = Some(id);
                app.folder_systems.last_was_load = true;
            }
            answers.send(Event::Finished { id, outcome }).unwrap();
            app.poll(&context);
        };
        let good = || {
            if load {
                library()
            } else {
                Payload::FolderSystems(nothing_found())
            }
        };
        run(&mut app, Err("the disk is busy".into()));
        assert!(shown(&app).starts_with(title), "{}", shown(&app));
        run(&mut app, Ok(good()));
        assert!(app.notice.is_none(), "{}", shown(&app));
        // Something else is said as well: only the reading's own line goes.
        run(&mut app, Err("the disk is busy".into()));
        add_to_notice(
            &mut app.notice,
            Notice {
                message: "Renaming could not finish.".into(),
                done: false,
                technical: String::new(),
            },
        );
        run(&mut app, Ok(good()));
        assert_eq!(shown(&app), "Renaming could not finish.");
        app.notice = None;
    }
}

#[test]
fn something_that_stopped_part_way_is_a_failed_activity_and_still_refreshes_the_page() {
    use super::backend::{Backend, Event, Payload};
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let (requests, _seen) = std::sync::mpsc::channel();
    let (answers, events) = std::sync::mpsc::channel();
    app.backend = Backend::with_channels(requests, events);
    let id = app
        .activity
        .queue("Confirming folder systems", Route::FolderSystems, false);
    app.activity.start(id);
    app.folder_systems.job = Some(id);
    let mut found = nothing_found();
    found.note = Some("Confirming stopped part-way (disk full).".into());
    found.stopped_part_way = Some("disk full".into());
    answers
        .send(Event::Finished {
            id,
            outcome: Ok(Payload::FolderSystems(found)),
        })
        .unwrap();
    // The one place the backend's answers are taken (the page frame calls it
    // on routes that draw the shell).
    app.poll(&context);
    assert_eq!(app.activity.failed(), 1, "not a finished activity");
    assert!(app.folder_systems.job.is_none(), "the page took the answer");
    assert!(
        app.folder_systems
            .result
            .as_deref()
            .is_some_and(|text| text.contains("part-way")),
        "the page says part was done"
    );
}

#[test]
fn the_automatic_reread_keeps_an_error_a_person_s_action_left_and_an_outdated_read_keeps_the_folder_to_tick()
 {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.folder_systems.error = Some("nothing could be confirmed".into());
    app.folder_systems.error_from_action = true;
    app.folder_systems.job = Some(1);
    app.finish_folder_systems(Ok(nothing_found()));
    assert!(
        app.folder_systems.error.is_some(),
        "the re-read must not wipe it"
    );
    // An error from the automatic read itself is cleared by a good read.
    app.folder_systems.error_from_action = false;
    app.folder_systems.job = Some(2);
    app.finish_folder_systems(Ok(nothing_found()));
    assert!(app.folder_systems.error.is_none());
    // A read the library has since outdated does not use up the folder to tick.
    app.folder_systems.wanted = Some(("/games/C64".into(), "Commodore 64".into()));
    app.folder_systems.job = Some(3);
    app.folder_systems.library_changed_during_read = true;
    app.finish_folder_systems(Ok(nothing_found()));
    assert!(app.folder_systems.wanted.is_some());
    app.folder_systems.job = Some(4);
    app.finish_folder_systems(Ok(nothing_found()));
    assert!(
        app.folder_systems.wanted.is_none(),
        "the current read uses it"
    );
}

#[test]
fn a_count_taken_while_the_library_changed_is_not_kept_and_the_page_is_read_again() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let key = (
        std::path::PathBuf::from("/games/Disks"),
        "Commodore 64".to_string(),
    );
    let counted = || {
        let mut found = nothing_found();
        found.effect = Some((key.0.clone(), key.1.clone(), Default::default()));
        found
    };
    app.folder_systems.effects_asked.insert(key.clone());
    app.folder_systems.job = Some(1);
    app.folder_systems.library_changed_during_read = true;
    app.finish_folder_systems(Ok(counted()));
    assert!(
        app.folder_systems.effects.is_empty(),
        "an outdated count is not kept"
    );
    assert!(!app.folder_systems.loaded, "the page is read again");
    assert!(!app.folder_systems.effects_asked.contains(&key));
    // A count with no change meanwhile is kept.
    app.folder_systems.job = Some(2);
    app.finish_folder_systems(Ok(counted()));
    assert!(app.folder_systems.effects.contains_key(&key));
}

#[test]
fn the_reload_after_a_look_is_quiet_and_waits_for_a_running_load() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    // Nothing to read: nothing happens.
    assert!(!app.take_folder_names_reload());
    app.folder_names_reload = true;
    // A load is running: wait, and keep the request.
    app.load_job = Some(1);
    assert!(!app.take_folder_names_reload());
    assert!(app.folder_names_reload, "the request is kept, not lost");
    app.load_job = None;
    // Now it runs, once, and quietly (the list keeps its place).
    assert!(app.take_folder_names_reload());
    assert!(app.quiet_reload);
    assert!(!app.folder_names_reload);
    assert!(!app.take_folder_names_reload());
}

#[test]
fn no_look_starts_after_a_failed_second_part_of_the_read() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let mut library = Library::new(vec![archive(1, "Look Fixture", None)]);
    library.checks_failed();
    app.library = Arc::new(library);
    app.look_at_folder_names_if_due();
    assert!(!app.folder_names_running, "no look after a failed read");
    // The same library, read completely, is looked at.
    app.library = Arc::new(Library::new(vec![archive(1, "Look Fixture", None)]));
    app.look_at_folder_names_if_due();
    assert!(app.folder_names_running);
}

fn arrive(same_games: bool) -> App {
    let context = egui::Context::default();
    let mut first = Library::new(
        (1..=5)
            .map(|id| archive(id, &format!("Look Game {id}"), Some("SNES")))
            .collect(),
    );
    first.mark_checks_pending();
    let mut games: Vec<_> = (1..=5)
        .map(|id| archive(id, &format!("Look Game {id}"), Some("SNES")))
        .collect();
    if !same_games {
        games.insert(0, archive(100, "Look Game 0", Some("PS3")));
    }
    let mut whole = Library::new(games);
    whole.checks_done();
    let mut app = fixture(&context);
    let id = app.activity.queue_with(
        "Loading library",
        Route::BrowsePlay,
        activity::CancelPolicy::SafeNow,
    );
    app.first_rows_arrived(id, Arc::new(first));
    assert!(
        !app.folder_names_running,
        "no look on the first rows, which are not verified yet"
    );
    app.library_loaded(id, Arc::new(whole));
    app
}

#[test]
fn the_look_starts_once_the_complete_library_replaces_the_first_rows_in_place() {
    assert!(arrive(true).folder_names_running);
}

#[test]
fn the_look_starts_once_after_an_ordinary_reload_of_a_changed_library() {
    assert!(arrive(false).folder_names_running);
}

fn asked(name: &str) -> archivefs_core::unsystemed_folders::UnsystemedFolder {
    archivefs_core::unsystemed_folders::UnsystemedFolder {
        folder: format!("/home/user/games/{name}").into(),
        games: 1,
        guessed: 0,
        kinds: vec![archivefs_core::unsystemed_folders::Kind {
            extension: Some(".d64".into()),
            games: 1,
            paths: Vec::new(),
            systems: vec!["Commodore 64"],
        }],
        together: vec!["Commodore 64"],
        suggested: None,
        disks_say: None,
        format_says: None,
        reach: None,
    }
}

/// "Say which system" on Identify Games opens Detect Systems with that very
/// folder first, not somewhere among the others.
#[test]
fn the_folder_identify_games_asked_about_is_the_first_question() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let mut found = nothing_found();
    found.unsystemed = archivefs_core::unsystemed_folders::Unsystemed {
        folders: vec![asked("disks-one"), asked("disks-two"), asked("disks-three")],
        total_games: 3,
    };
    app.finish_folder_systems(Ok(found));
    app.open_folder_question("/home/user/games/disks-three".into());
    assert!(app.router.current == Route::FolderSystems);
    // The page is read again when it opens; this read has just ended.
    app.folder_systems.loaded = true;
    let strings = text(&frame(&context, &mut app, [1280.0, 1400.0]));
    let at = |name: &str| {
        strings
            .iter()
            .position(|shown| shown == name)
            .unwrap_or_else(|| panic!("{name} is not shown: {strings:?}"))
    };
    assert!(at("disks-three") < at("disks-one"));
    assert!(
        at("disks-one") < at("disks-two"),
        "the others keep their order"
    );
    assert!(!app.folder_systems.show_first, "brought into view once");
    // Opened in another way, no folder is put first.
    app.open_folder_systems(None);
    assert!(app.folder_systems.first.is_none());
}

/// It got its system meanwhile: that is said, and the page does not jump to
/// somebody else's question.
#[test]
fn an_asked_folder_that_has_its_system_by_now_is_said_to_need_no_answer() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let read = |names: &[&str]| {
        let mut found = nothing_found();
        found.unsystemed.folders = names.iter().map(|name| asked(name)).collect();
        Ok(found)
    };
    for others in [&["disks-one"][..], &[]] {
        app.open_folder_question("/home/user/games/disks-three".into());
        // An outdated read decides nothing.
        app.folder_systems.library_changed_during_read = true;
        app.finish_folder_systems(read(others));
        assert!(app.folder_systems.first.is_some() && app.folder_systems.show_first);
        app.finish_folder_systems(read(others));
        assert!(app.folder_systems.first.is_none() && !app.folder_systems.show_first);
        assert_eq!(
            app.folder_systems.result.take().as_deref(),
            Some("'disks-three' no longer needs an answer.")
        );
    }
    // Answered on this page: the result of the answer stays, nothing is added.
    app.open_folder_question("/home/user/games/disks-three".into());
    app.finish_folder_systems(read(&["disks-three"]));
    app.folder_systems.show_first = false;
    let mut answered = nothing_found();
    answered.note = Some("1 folder confirmed.".into());
    app.finish_folder_systems(Ok(answered));
    assert_eq!(
        app.folder_systems.result.as_deref(),
        Some("1 folder confirmed.")
    );
    assert!(app.folder_systems.first.is_none());
}

/// Folders may still get their system from their names: until that is done and
/// the library was read again, no number on Identify Games is final.
#[test]
fn identify_games_is_not_final_while_folder_names_are_looked_at() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.auto_identify.counts = Some(Default::default());
    // No further count comes: only the folder names are looked at here.
    app.auto_identify.stopped_for_session = true;
    assert!(app.identify_settled());
    app.folder_names_running = true;
    assert!(!app.identify_settled());
    app.folder_names_running = false;
    app.folder_names_reload = true;
    assert!(!app.identify_settled());
    app.folder_names_reload = false;
    assert!(app.identify_settled());
}

/// While the start carries the earlier checks over, its writer holds the
/// library for a moment: a read that meets it is early, not a failure. No
/// failure card; the library is read again.
/// Any other error is still shown.
#[test]
fn a_library_read_that_meets_the_carry_over_writer_waits_instead_of_failing() {
    use super::backend::{Backend, Event};
    let busy = "database error: failed to read current DAT evidence: your library is busy right \
                now because another task is saving to it (database is locked)";
    for (error, waits) in [
        (busy, true),
        ("database error: the disk could not be read", false),
    ] {
        let context = egui::Context::default();
        let mut app = fixture(&context);
        let (requests, _seen) = std::sync::mpsc::channel();
        let (answers, events) = std::sync::mpsc::channel();
        app.backend = Backend::with_channels(requests, events);
        app.loaded = false;
        app.load_job = Some(21);
        app.auto_identify.carry_over_running();
        assert!(
            app.auto_identify.carrying_over(),
            "a fresh start carries over"
        );
        answers
            .send(Event::Finished {
                id: 21,
                outcome: Err(error.into()),
            })
            .unwrap();
        app.poll(&context);
        assert_eq!(app.library_failure.is_none(), waits, "{error}");
        assert_eq!(app.library_reload_wanted, waits, "{error}");
    }
}

/// A lock that is still there after the carry-over is read again a few times by
/// itself, then shown with its Retry; and Retry really reads the library again.
#[test]
fn a_library_that_stays_busy_is_read_again_a_few_times_then_shown_and_retry_reads() {
    use super::backend::{Backend, Event};
    let busy = "database error: failed to read current DAT evidence: your library is busy right \
                now because another task is saving to it (database is locked)";
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let (requests, seen) = std::sync::mpsc::channel();
    let (answers, events) = std::sync::mpsc::channel();
    app.backend = Backend::with_channels(requests, events);
    app.loaded = false;
    assert!(
        !app.auto_identify.carrying_over(),
        "no carry-over is running"
    );
    for attempt in 1..=4 {
        app.load_job = Some(30 + attempt);
        answers
            .send(Event::Finished {
                id: 30 + attempt,
                outcome: Err(busy.into()),
            })
            .unwrap();
        app.poll(&context);
        // The first three wait and read again; the fourth is shown.
        assert_eq!(
            app.library_failure.is_none(),
            attempt <= 3,
            "attempt {attempt}"
        );
        assert_eq!(app.library_reload_wanted, attempt <= 3, "attempt {attempt}");
        app.library_reload_wanted = false;
    }
    // Retry reads again and counts from the start.
    while seen.try_recv().is_ok() {}
    app.load_job = None;
    app.retry_library_load();
    assert!(app.load_job.is_some(), "Retry started a read");
    assert!(seen.try_recv().is_ok(), "Retry asked the backend to read");
    assert_eq!(app.busy_rereads, 0);
}
