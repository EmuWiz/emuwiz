use super::*;
use archivefs_core::dat::reaudit::ReauditReport;
use std::sync::Mutex;

fn ready() -> Frame {
    Frame {
        ready: true,
        loading: false,
        others_busy: false,
        gaming: false,
    }
}

fn report(verified: usize, saved: usize, left: usize) -> AutoPassReport {
    AutoPassReport {
        recheck: Some(ReauditReport {
            planned: verified,
            verified,
            saved,
            ..Default::default()
        }),
        first_match: None,
        left_for_later: left,
        settled_before: 0,
        retry_later: 0,
        held: None,
        backup_taken: None,
        plan_kept: false,
        catalogues_changed: false,
        titles_read: 0,
        switch_contents_read: 0,
        end_line: String::new(),
        measured: None,
    }
}

/// Runs `job` as a pass and waits for it to finish.
fn run(
    state: &mut State,
    now: Instant,
    job: impl FnOnce(
        &AtomicBool,
        &AtomicBool,
        &dyn Fn(AutoPassProgress),
    ) -> Result<AutoPassReport, String>
    + Send
    + 'static,
) {
    state.start_with(job);
    let deadline = Instant::now() + Duration::from_secs(10);
    while state.busy() {
        assert!(Instant::now() < deadline, "the pass never finished");
        std::thread::sleep(Duration::from_millis(5));
        state.poll(now);
    }
}

#[test]
fn nothing_starts_before_the_library_and_preferences_are_ready_or_before_the_delay() {
    let mut state = State::default();
    let t0 = Instant::now();
    assert!(!state.tick(t0, Frame::default()));
    assert!(
        !state.tick(t0, ready()),
        "starts only after the first delay"
    );
    assert!(!state.tick(t0 + FIRST_DELAY - Duration::from_millis(1), ready()));
    assert!(state.tick(t0 + FIRST_DELAY, ready()));
}

#[test]
fn a_pass_that_ends_asks_to_give_its_free_memory_back() {
    let asked = || crate::gui_v2::free_later::ASKED.with(std::cell::Cell::get);
    let mut state = State::default();
    let before = asked();
    run(&mut state, Instant::now(), |_, _, _| Ok(report(1, 1, 0)));
    assert_eq!(asked(), before + 1, "finished");
    run(&mut state, Instant::now(), |_, _, _| Err("stopped".into()));
    assert_eq!(asked(), before + 2, "stopped or failed");
}

#[test]
fn switched_off_or_stopped_for_the_session_it_never_starts() {
    let t0 = Instant::now();
    let later = t0 + FIRST_DELAY * 10;
    let mut off = State::default();
    off.set_enabled(false, t0);
    off.tick(t0, ready());
    assert!(!off.tick(later, ready()));
    assert!(off.status_line().starts_with("Off."));

    let mut stopped = State::default();
    stopped.tick(t0, ready());
    stopped.stop_for_session();
    assert!(!stopped.tick(later, ready()));
    stopped.resume(later);
    assert!(stopped.tick(later, ready()));
}

#[test]
fn it_does_not_start_while_other_library_work_or_a_load_runs() {
    let mut state = State::default();
    let t0 = Instant::now();
    state.tick(t0, ready());
    let later = t0 + FIRST_DELAY;
    let busy = Frame {
        others_busy: true,
        ..ready()
    };
    assert!(!state.tick(later, busy));
    assert!(
        state
            .status_line()
            .starts_with("Paused while you work on your library")
    );
    let loading = Frame {
        loading: true,
        ..ready()
    };
    assert!(!state.tick(later, loading));
    assert!(state.tick(later, ready()));
}

#[test]
fn other_work_beginning_stops_the_running_pass_and_it_tries_again_later() {
    let mut state = State::default();
    let t0 = Instant::now();
    state.tick(t0, ready());
    let (go, wait) = mpsc::channel::<()>();
    let seen_busy = Arc::new(Mutex::new(false));
    let seen = seen_busy.clone();
    state.start_with(move |cancel, others, _| {
        wait.recv().unwrap();
        *seen.lock().unwrap() = others.load(Ordering::Relaxed);
        assert!(cancel.load(Ordering::Relaxed), "the pass was asked to stop");
        Ok(AutoPassReport {
            held: Some(AutoPassHeld::Busy),
            ..report(1, 1, 5)
        })
    });
    let now = t0 + FIRST_DELAY;
    let busy = Frame {
        others_busy: true,
        ..ready()
    };
    assert!(!state.tick(now, busy));
    go.send(()).unwrap();
    while state.busy() {
        std::thread::sleep(Duration::from_millis(5));
        state.poll(now);
    }
    assert!(*seen_busy.lock().unwrap(), "the worker saw the other work");
    // The set saved before the stop is kept and the library reloads.
    assert!(state.take_saved());
    assert_eq!(state.totals.verified, 1);
    // Not again straight away, and not while the other work runs.
    assert!(!state.tick(now + Duration::from_secs(1), ready()));
    assert!(!state.tick(now + AFTER_OTHER_WORK, busy));
    assert!(state.tick(now + AFTER_OTHER_WORK, ready()));
}

#[test]
fn a_pass_that_leaves_games_for_later_is_followed_by_another_then_it_rests() {
    let mut state = State::default();
    let t0 = Instant::now();
    state.tick(t0, ready());
    run(&mut state, t0, |_, _, _| Ok(report(3, 3, 7)));
    assert!(state.take_saved());
    assert!(!state.tick(t0, ready()));
    assert!(state.tick(t0 + NEXT_PASS, ready()));
    run(&mut state, t0, |_, _, _| Ok(report(7, 7, 0)));
    assert!(state.up_to_date);
    assert_eq!(state.totals.verified, 10);
    // Nothing more is due until something changes.
    assert!(!state.tick(t0 + FIRST_DELAY * 100, ready()));
}

#[test]
fn a_pass_names_the_games_it_saved_and_asks_for_everything_only_when_more_changed() {
    let named = |games: &[i64]| {
        let mut made = report(games.len(), games.len(), 0);
        made.recheck.as_mut().unwrap().saved_games = games.to_vec();
        made
    };
    let mut state = State::default();
    let now = Instant::now();
    state.tick(now, ready());
    let first = named(&[4, 7]);
    run(&mut state, now, |_, _, _| Ok(first));
    let second = named(&[9]);
    run(&mut state, now, |_, _, _| Ok(second));
    assert_eq!(state.take_what_was_saved(), Saved::Games(vec![4, 7, 9]));
    assert_eq!(state.take_what_was_saved(), Saved::Nothing);
    // Titles read from inside files are shown too, with no game to check.
    let mut titles = report(0, 0, 0);
    titles.titles_read = 3;
    run(&mut state, now, |_, _, _| Ok(titles));
    assert_eq!(state.take_what_was_saved(), Saved::Games(Vec::new()));
    // A file found to be an update is no game of its own: every total changes.
    let mut contents = report(0, 0, 0);
    contents.switch_contents_read = 1;
    run(&mut state, now, |_, _, _| Ok(contents));
    assert_eq!(state.take_what_was_saved(), Saved::Anything);
    // Updated lists can say something else about every game.
    let mut updated = named(&[4]);
    updated.catalogues_changed = true;
    run(&mut state, now, |_, _, _| Ok(updated));
    assert_eq!(state.take_what_was_saved(), Saved::Anything);
    // So can results that moved to other lists, also when a page has already
    // been told of them; once shown, the next check names its games again.
    state.results_moved_flag().store(true, Ordering::Relaxed);
    assert!(state.take_results_moved());
    let third = named(&[4]);
    run(&mut state, now, |_, _, _| Ok(third));
    assert_eq!(state.take_what_was_saved(), Saved::Anything);
    let fourth = named(&[5]);
    run(&mut state, now, |_, _, _| Ok(fourth));
    assert_eq!(state.take_what_was_saved(), Saved::Games(vec![5]));
}

/// Titles inside files are read after the games were checked, for minutes:
/// the checked games are shown before that, and once.
#[test]
fn checked_games_are_named_before_the_titles_inside_files_are_read() {
    let mut state = State::default();
    let now = Instant::now();
    state.tick(now, ready());
    let (read_on, wait) = std::sync::mpsc::channel::<()>();
    state.start_with(move |_, _, progress| {
        progress(AutoPassProgress::GamesSaved(Some(vec![4, 7])));
        wait.recv().unwrap();
        let mut made = report(2, 2, 0);
        made.recheck.as_mut().unwrap().saved_games = vec![4, 7];
        made.titles_read = 1;
        Ok(made)
    });
    let mut named = Saved::Nothing;
    while named == Saved::Nothing {
        std::thread::sleep(Duration::from_millis(5));
        state.poll(now);
        named = state.take_what_was_saved();
    }
    assert_eq!(named, Saved::Games(vec![4, 7]));
    assert!(state.busy(), "the titles are still being read");
    read_on.send(()).unwrap();
    while state.busy() {
        std::thread::sleep(Duration::from_millis(5));
        state.poll(now);
    }
    assert_eq!(
        state.take_what_was_saved(),
        Saved::Games(Vec::new()),
        "then the titles, without the games again"
    );
}

#[test]
fn its_own_reload_is_not_a_reason_to_look_again_but_another_reload_is() {
    let mut state = State::default();
    let t0 = Instant::now();
    state.tick(t0, ready());
    run(&mut state, t0, |_, _, _| Ok(report(2, 2, 0)));
    assert!(state.take_saved());
    let loading = Frame {
        loading: true,
        ..ready()
    };
    // The reload it asked for.
    state.tick(t0, loading);
    state.tick(t0, ready());
    assert!(!state.tick(t0 + FIRST_DELAY * 100, ready()));
    // A scan or a catalogue change reloads the library.
    let t1 = t0 + FIRST_DELAY * 100;
    state.tick(t1, loading);
    state.tick(t1, ready());
    assert!(state.tick(t1 + FIRST_DELAY, ready()));
}

static LIBRARY_FILES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
fn library_files() -> Option<u64> {
    Some(LIBRARY_FILES.load(Ordering::SeqCst))
}

#[test]
fn a_reload_that_changed_nothing_is_not_planned_again_but_a_changed_library_is() {
    let mut state = State {
        library_state: library_files,
        ..State::default()
    };
    LIBRARY_FILES.store(10, Ordering::SeqCst);
    let t0 = Instant::now();
    state.tick(t0, ready());
    run(&mut state, t0, |_, _, _| Ok(report(0, 0, 0)));
    assert!(state.up_to_date);
    let loading = Frame {
        loading: true,
        ..ready()
    };
    let t1 = t0 + FIRST_DELAY * 100;
    // Another page reloads the library; nothing changed since the pass found
    // nothing to do: no plan, no count, no pass, the library is not "new".
    let loaded = state.library_loaded;
    state.tick(t1, loading);
    state.tick(t1, ready());
    assert!(!state.tick(t1 + FIRST_DELAY, ready()));
    assert_eq!(state.library_loaded, loaded);
    assert!(state.up_to_date);
    // A rename (or anything else) wrote to the library: now it is planned.
    LIBRARY_FILES.store(11, Ordering::SeqCst);
    let t2 = t1 + FIRST_DELAY * 100;
    state.tick(t2, loading);
    state.tick(t2, ready());
    assert_eq!(state.library_loaded, loaded + 1);
    assert!(
        !state.tick(t2 + FIRST_DELAY / 2, ready()),
        "waits for quiet"
    );
    assert!(state.tick(t2 + FIRST_DELAY, ready()));
}

#[test]
fn a_library_whose_state_cannot_be_read_is_always_planned() {
    fn unreadable() -> Option<u64> {
        None
    }
    let mut state = State {
        library_state: unreadable,
        ..State::default()
    };
    let t0 = Instant::now();
    state.tick(t0, ready());
    run(&mut state, t0, |_, _, _| Ok(report(0, 0, 0)));
    let loading = Frame {
        loading: true,
        ..ready()
    };
    let t1 = t0 + FIRST_DELAY * 100;
    state.tick(t1, loading);
    state.tick(t1, ready());
    assert!(state.tick(t1 + FIRST_DELAY, ready()));
}

#[test]
fn a_closed_writer_gate_or_a_failure_waits_longer_and_says_why() {
    let mut state = State::default();
    let t0 = Instant::now();
    state.tick(t0, ready());
    run(&mut state, t0, |_, _, _| {
        Ok(AutoPassReport {
            held: Some(AutoPassHeld::Gate(
                "another EmuWiz that could write to this library's folders is running".into(),
            )),
            ..Default::default()
        })
    });
    assert!(!state.take_saved());
    assert!(
        state
            .status_line()
            .contains("another EmuWiz that could write to this library's folders is running")
    );
    // A closed gate is looked at again after 30 s, not 300 s: the owner's
    // identification waited five minutes behind a test copy that was gone.
    assert!(!state.tick(
        t0 + AFTER_OTHER_WORK - std::time::Duration::from_secs(1),
        ready()
    ));
    assert!(state.tick(t0 + AFTER_OTHER_WORK, ready()));
    run(&mut state, t0, |_, _, _| Err("no library yet".into()));
    assert!(!state.take_saved());
    assert!(state.status_line().contains("no library yet"));
}

#[test]
fn a_process_it_cannot_inspect_is_said_plainly_with_the_raw_text_kept_for_advanced() {
    let raw = "cannot inspect running process /proc/1873 ('python3'): Permission denied (os error 13); journal work is disabled. Nothing was changed";
    let mut state = State::default();
    let t0 = Instant::now();
    state.tick(t0, ready());
    run(&mut state, t0, |_, _, _| {
        Ok(AutoPassReport {
            held: Some(AutoPassHeld::Gate(raw.into())),
            ..Default::default()
        })
    });
    let line = state.status_line();
    assert!(line.contains("cannot check whether another copy of it is running"));
    assert!(!line.contains("/proc/1873") && !line.contains("os error"));
    assert_eq!(state.problem_details.as_deref(), Some(raw));
    // A reason already in plain words is shown as it is, with no details.
    run(&mut state, t0, |_, _, _| {
        Ok(AutoPassReport {
            held: Some(AutoPassHeld::Gate(
                "another EmuWiz that could write to this library's folders is running".into(),
            )),
            ..Default::default()
        })
    });
    assert!(
        state
            .status_line()
            .contains("another EmuWiz that could write to this library's folders is running")
    );
    assert!(state.problem_details.is_none());
}

#[test]
fn progress_is_shown_while_a_pass_runs() {
    let mut state = State::default();
    let t0 = Instant::now();
    let (go, wait) = mpsc::channel::<()>();
    state.start_with(move |_, _, progress| {
        progress(AutoPassProgress::Phase {
            phase: AutoPhase::FirstMatch,
            games: 40,
        });
        progress(AutoPassProgress::Run(ReauditProgress::SetSaved {
            verified: 8,
            no_match: 2,
            ambiguous: 0,
            not_checked: 0,
        }));
        wait.recv().unwrap();
        Ok(report(0, 0, 0))
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    while state.running.as_ref().is_none_or(|r| r.done < 10) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
        state.poll(t0);
    }
    assert!(
        state
            .status_line()
            .starts_with("Identifying games not checked before: 10 of 40."),
        "{}",
        state.status_line()
    );
    // A page that lists games hears of them before the pass has ended.
    assert!(state.take_set_saved() && !state.take_set_saved());
    assert!(state.busy());
    go.send(()).unwrap();
    while state.busy() {
        std::thread::sleep(Duration::from_millis(5));
        state.poll(t0);
    }
}

#[test]
fn switching_it_off_is_saved_and_read_back_and_the_default_is_not_written() {
    use super::super::backend::Preferences;
    let default = serde_json::to_value(Preferences::default()).unwrap();
    assert!(default.get("auto_identify").is_none(), "{default}");
    let off = Preferences {
        auto_identify: false,
        ..Default::default()
    };
    let saved = serde_json::to_string(&off).unwrap();
    let read: Preferences = serde_json::from_str(&saved).unwrap();
    assert!(!read.auto_identify);
    // A file written before this setting existed reads as on.
    let older: Preferences = serde_json::from_str("{}").unwrap();
    assert!(older.auto_identify);
}

#[test]
fn a_backup_that_cannot_be_made_waits_longer_and_says_nothing_was_saved() {
    let mut state = State::default();
    let t0 = Instant::now();
    state.tick(t0, ready());
    run(&mut state, t0, |_, _, _| {
        Ok(AutoPassReport {
            held: Some(AutoPassHeld::Backup("not enough free space".into())),
            left_for_later: 0,
            ..Default::default()
        })
    });
    assert!(!state.take_saved());
    let status = state.status_line();
    assert!(status.contains("library backup is needed"), "{status}");
    assert!(
        status.contains("not enough free space") && status.contains("Nothing was read or saved")
    );
    assert!(!state.tick(t0 + AFTER_OTHER_WORK, ready()));
    assert!(state.tick(t0 + AFTER_REFUSAL, ready()));
}

#[test]
fn the_backup_taken_before_the_first_save_is_named_once_up_to_date() {
    let mut state = State::default();
    let t0 = Instant::now();
    state.tick(t0, ready());
    run(&mut state, t0, |_, _, _| {
        Ok(AutoPassReport {
            backup_taken: Some(archivefs_core::VerifiedLibraryBackup {
                backup_path: "/x/library.db.before-auto-identify-1.backup".into(),
                sha256: String::new(),
                size_bytes: 1,
                schema: 1,
                created_unix: 1,
            }),
            ..report(2, 2, 0)
        })
    });
    assert!(state.status_line().ends_with(
        "A verified library backup was taken first: library.db.before-auto-identify-1.backup."
    ));
}

/// The window wakes itself for a due or running pass whatever page shows,
/// at a calm pace, and not at all once switched off or stopped.
#[test]
fn the_window_wakes_itself_for_pending_passes_on_any_page() {
    let mut state = State::default();
    let t0 = Instant::now();
    assert_eq!(state.wake_after(t0), None, "nothing pending yet");
    state.tick(t0, ready());
    assert_eq!(state.wake_after(t0), Some(FIRST_DELAY));
    // Due but held by other work: looked at again calmly, never every frame.
    assert_eq!(state.wake_after(t0 + FIRST_DELAY * 2), Some(WHILE_RUNNING));
    let (go, wait) = mpsc::channel::<()>();
    state.start_with(move |_, _, _| {
        wait.recv().unwrap();
        Ok(report(1, 1, 0))
    });
    assert_eq!(state.wake_after(t0), Some(WHILE_RUNNING), "while running");
    go.send(()).unwrap();
    while state.busy() {
        std::thread::sleep(Duration::from_millis(5));
        state.poll(t0);
    }
    assert_eq!(state.wake_after(t0), None, "up to date");
    state.set_enabled(false, t0);
    state.resume(t0);
    assert_eq!(state.wake_after(t0), None, "switched off");
}

/// Loading pictures and checking setup or emulator readiness neither read
/// nor change the library: they never hold automatic identification back,
/// however long they run. A job that does work on the library still does.
#[test]
fn display_work_does_not_hold_it_back_but_library_work_does() {
    use super::super::activity::Activity;
    use super::super::routes::{Route, Section};
    let mut activity = Activity::default();
    let pictures = activity.queue("Loading artwork", Route::Section(Section::Games), true);
    activity.not_library_work(pictures);
    activity.start(pictures);
    let setup = activity.queue(
        "Checking EmuWiz setup",
        Route::Section(Section::Setup),
        false,
    );
    activity.not_library_work(setup);
    assert_eq!(activity.active(), 2, "both still show in Activity");
    assert!(!activity.library_work_active());
    let scan = activity.queue(
        "Scanning your game folders",
        Route::Section(Section::Games),
        true,
    );
    assert!(
        activity.library_work_active(),
        "unmarked jobs are library work"
    );
    activity.finish(scan, "Done.".into(), None);
    assert!(!activity.library_work_active());

    // The application's own answer, with the display jobs it starts itself.
    let context = egui::Context::default();
    let mut app = super::super::tests::fixture(&context);
    app.load_job = None;
    app.scan_job = None;
    for id in app.activity.jobs.keys().copied().collect::<Vec<_>>() {
        app.activity.finish(id, "Done.".into(), None);
    }
    let pictures = app
        .activity
        .queue("Loading artwork", Route::Section(Section::Games), true);
    app.activity.not_library_work(pictures);
    app.activity.start(pictures);
    assert!(
        !app.other_library_work(),
        "pictures loading does not hold it back"
    );
    let job = app.activity.queue(
        "Moving the duplicate copy",
        Route::Section(Section::Games),
        false,
    );
    app.activity.start(job);
    assert!(app.other_library_work(), "library work does");
}

/// A run keeps its plans between passes only until the library is read
/// again for another reason (a scan, a catalogue change): then the next pass
/// plans afresh, and a pass that was running meanwhile cannot put back what
/// it planned before.
#[test]
fn another_reload_drops_the_kept_plans_and_a_running_pass_cannot_restore_them() {
    use archivefs_core::dat::auto_identify::AutoPassPlans;
    let mut state = State::default();
    let t0 = Instant::now();
    state.tick(t0, ready());
    let shared = state.plans();
    let (taken, generation) = shared.lock().unwrap().take();
    assert!(taken.is_none());
    shared
        .lock()
        .unwrap()
        .put_back(Some(AutoPassPlans::default()), generation);
    assert!(
        shared.lock().unwrap().is_kept(),
        "a finished pass keeps the rest"
    );

    // Its own reload after saving keeps them.
    state.saved = Saved::Anything;
    assert!(state.take_saved());
    state.tick(
        t0,
        Frame {
            loading: true,
            ..ready()
        },
    );
    state.tick(t0, ready());
    assert!(
        shared.lock().unwrap().is_kept(),
        "its own reload keeps the plans"
    );

    // A pass takes them; meanwhile a scan reloads the library.
    let (_, generation) = shared.lock().unwrap().take();
    state.tick(
        t0,
        Frame {
            loading: true,
            ..ready()
        },
    );
    state.tick(t0, ready());
    shared
        .lock()
        .unwrap()
        .put_back(Some(AutoPassPlans::default()), generation);
    assert!(
        !shared.lock().unwrap().is_kept(),
        "plans from before the reload are not put back"
    );
}

#[test]
fn a_running_game_holds_identification_back_and_it_says_why() {
    let now = Instant::now();
    let mut state = State::default();
    state.tick(now, ready());
    state.gaming = Some("retroarch".into());
    let later = now + FIRST_DELAY + Duration::from_secs(1);
    let playing = Frame {
        gaming: true,
        ..ready()
    };
    assert!(!state.tick(later, playing), "no pass starts while playing");
    assert!(state.waiting_for_other_work);
    assert!(
        state.status_line().contains("retroarch"),
        "{}",
        state.status_line()
    );
    // It carries on by itself once the game has closed.
    assert!(state.tick(later, ready()));
}

#[test]
fn the_collection_line_counts_current_games_and_leaves_old_locations_out() {
    use archivefs_core::dat::collection_counts::{Buckets, CollectionCounts};
    let counts = CollectionCounts {
        archive_records: 12,
        historical_records: 2,
        all: Buckets {
            current_games: 10,
            verified: 6,
            checked_no_match: 1,
            ready_to_check: 3,
            ..Default::default()
        },
        ..Default::default()
    };
    let line = counts_text(&counts);
    assert!(line.contains("10 current games"), "{line}");
    assert!(line.contains("6 verified"), "{line}");
    assert!(line.contains("1 checked, no catalogue entry"), "{line}");
    assert!(line.contains("3 awaiting first check, ready"), "{line}");
    assert!(line.contains("2 old locations"), "{line}");
}

/// Special lists (updates, discs outside Redump) settle little: every text says
/// so, and what a list EmuWiz keeps did is not told as the work of a new one.
#[test]
fn special_and_managed_lists_are_told_apart_in_the_counts() {
    use archivefs_core::dat::catalogue_selection::ListsInUse;
    use archivefs_core::dat::collection_counts::{Buckets, CollectionCounts};
    let part = Buckets {
        current_games: 3,
        checked_no_match: 1,
        checked_unsettled: 2,
        ..Default::default()
    };
    let all = Buckets {
        current_games: 6,
        checked_no_match: 2,
        checked_unsettled: 4,
        ..Default::default()
    };
    let special = ListsInUse::default();
    let managed = ListsInUse {
        normal: true,
        managed: true,
    };
    let counts = CollectionCounts {
        archive_records: 6,
        all,
        by_system: [
            ("GameCube".to_string(), part.clone()),
            ("Game Boy Advance".into(), part),
        ]
        .into(),
        lists: [
            ("GameCube".to_string(), special),
            ("Game Boy Advance".into(), managed),
        ]
        .into(),
        ..Default::default()
    };
    let line = counts_text(&counts);
    for words in [
        "1 checked, no catalogue entry",
        "2 checked but not settled",
        "3 checked with special lists only, no normal game list yet",
    ] {
        assert!(line.contains(words), "{line}");
    }
    let lines = system_lines(&counts);
    let of = |system: &str| lines.iter().find(|line| line.starts_with(system)).unwrap();
    assert!(of("GameCube:").contains("no normal game list is in use yet"));
    assert!(!of("Game Boy Advance:").contains("no normal game list"));

    let mut state = State::default();
    state.start_counts(|_| Ok(counts));
    let deadline = Instant::now() + Duration::from_secs(10);
    while state.counts.is_none() {
        assert!(Instant::now() < deadline, "the count never arrived");
        std::thread::sleep(Duration::from_millis(5));
        state.poll_counts();
    }
    let shared = state.status_part().by_system.unwrap();
    assert_eq!(shared.keys().collect::<Vec<_>>(), ["GameCube"]);
    // DAT Catalogues shows every system, also those with a managed list (they
    // stood there with 0 games), in the parts Identify Games uses.
    let tallies = state.status_part().tallies.unwrap();
    let of = |system: &str| {
        let (_, tally) = tallies
            .iter()
            .find(|(one, _)| archivefs_core::dat::catalogue_recognition::same_platform(one, system))
            .unwrap_or_else(|| panic!("{system}: {tallies:?}"));
        (
            tally.games,
            tally.not_listed,
            tally.not_confirmed,
            tally.no_catalogue,
        )
    };
    assert_eq!(of("Game Boy Advance"), (3, 1, 2, 0));
    assert_eq!(of("GameCube"), (3, 0, 0, 3), "only special lists");
}

#[test]
fn games_that_could_not_be_read_have_a_line_of_their_own() {
    use archivefs_core::dat::collection_counts::{Buckets, CollectionCounts};
    let all = Buckets {
        current_games: 10,
        verified: 9,
        tried_again_later: 1,
        ..Default::default()
    };
    let counts = CollectionCounts {
        all: all.clone(),
        by_system: [("Amiga".to_string(), all)].into(),
        ..Default::default()
    };
    let line = counts_text(&counts);
    assert!(
        line.contains("1 awaiting first check, tried again by itself"),
        "{line}"
    );
    assert!(!line.contains("ready"), "{line}");
    let lines = system_lines(&counts);
    assert!(
        lines[0].contains("1 awaiting first check, tried again by itself"),
        "{lines:?}"
    );
}

#[test]
fn the_collection_line_names_old_locations_whose_file_moved_and_points_to_clean_up() {
    use archivefs_core::dat::collection_counts::{Buckets, CollectionCounts};
    let counts = CollectionCounts {
        archive_records: 10,
        all: Buckets {
            current_games: 10,
            verified: 6,
            file_moved: 4,
            ..Default::default()
        },
        ..Default::default()
    };
    let line = counts_text(&counts);
    assert!(line.contains("6 current games: 6 verified."), "{line}");
    assert!(line.contains("4 old locations, file moved"), "{line}");
    assert!(line.contains("Clean Up Library"), "{line}");
    assert!(!line.contains("waiting"), "{line}");
}

#[test]
fn an_extras_list_is_only_ever_used_after_the_persons_own_request() {
    let mut state = State::default();
    assert!(
        state.extras_request.is_none(),
        "nothing is requested by itself"
    );
    state.note_extras_answer("list", "Game Boy Advance", Ok("Saved".into()));
    assert!(state.counts_stale, "an applied list is counted again");
    assert_eq!(state.extras_applied.len(), 1);
    // Taking it back removes it from the applied list.
    state.note_extras_answer("list", "", Ok("Saved".into()));
    assert!(state.extras_applied.is_empty());
    // A refusal changes nothing it tracks.
    state.note_extras_answer("other", "NES", Err("Not saved".into()));
    assert!(state.extras_applied.is_empty());
}

/// The one category of a game that is counted alone in `b`, in the order the
/// collection counts decide it (the first that applies).
fn primary_category(b: &archivefs_core::dat::collection_counts::Buckets) -> &'static str {
    use archivefs_core::dat::collection_counts::WaitingFor;
    let waiting = |why| b.waiting.contains_key(&why);
    let found: Vec<&'static str> = [
        (b.arcade_sets_checked > 0, "arcade_audited"),
        (b.verified_unconfirmed > 0, "verified_unconfirmed"),
        (b.verified > 0 && b.verified_unconfirmed == 0, "verified"),
        (b.needs_choice > 0, "needs_choice"),
        (b.checked_no_match > 0, "not_listed"),
        (b.file_moved > 0, "file_missing_or_moved"),
        (b.needs_checking_again > 0, "recheck"),
        (waiting(WaitingFor::FileAccess), "waiting_file_access"),
        (waiting(WaitingFor::Catalogue), "no_catalogue"),
        (waiting(WaitingFor::KindNotListed), "kind_not_listed"),
        (b.checked_unsettled > 0, "unsettled"),
        (b.ready_to_check > 0, "ready"),
        (b.tried_again_later > 0, "tried_again_later"),
        (waiting(WaitingFor::SystemKnown), "waiting_system_unknown"),
        (
            waiting(WaitingFor::NetworkStorage),
            "waiting_network_storage",
        ),
        (b.unplaced > 0, "unplaced"),
    ]
    .into_iter()
    .filter_map(|(is, name)| is.then_some(name))
    .collect();
    assert_eq!(found.len(), 1, "exactly one category: {b:?}");
    found[0]
}

/// Acceptance harness, never run by CI: puts every library record in exactly
/// one category, and writes `id, system, category` to
/// `EMUWIZ_ACCEPTANCE_OUT` and a table per system to the output. Fails when a
/// row does not add up. Refuses unless `EMUWIZ_ACCEPTANCE_COUNTS=1` and the
/// data, config and output paths are inside `EMUWIZ_ACCEPTANCE_SCRATCH` (a
/// disposable copy). Opens the library read-only and reads no game content.
#[test]
#[ignore = "acceptance harness: run by hand against a disposable copy"]
fn acceptance_identification_counts() {
    use std::collections::{BTreeMap, BTreeSet};
    use std::io::Write as _;
    if std::env::var("EMUWIZ_ACCEPTANCE_COUNTS").as_deref() != Ok("1") {
        return;
    }
    let scratch = std::fs::canonicalize(std::env::var("EMUWIZ_ACCEPTANCE_SCRATCH").unwrap())
        .expect("scratch folder");
    for name in ["EMUWIZ_DATA_HOME", "EMUWIZ_CONFIG_HOME"] {
        let path = std::fs::canonicalize(std::env::var(name).unwrap()).expect(name);
        assert!(
            path.starts_with(&scratch),
            "{name} is outside the scratch copy"
        );
    }
    let out = std::path::PathBuf::from(std::env::var("EMUWIZ_ACCEPTANCE_OUT").unwrap());
    let out_folder = std::fs::canonicalize(out.parent().unwrap()).unwrap();
    assert!(
        out_folder.starts_with(&scratch),
        "the output is outside the scratch copy"
    );
    let database = archivefs_core::default_database_path().unwrap();
    assert!(
        std::fs::canonicalize(&database)
            .unwrap()
            .starts_with(&scratch)
    );
    let configured: BTreeSet<i64> = archivefs_core::Database::open_read_only(&database)
        .unwrap()
        .list_source_folders()
        .unwrap()
        .into_iter()
        .map(|source| source.id)
        .collect();
    let snapshot = crate::dat_catalogue_picker::load_inventory_snapshot().unwrap();
    let started = std::time::Instant::now();
    let mut games: Vec<(i64, String, &'static str)> = Vec::new();
    let counts = archivefs_core::dat::collection_counts::collection_counts_by_game(
        &database,
        snapshot.inputs(),
        &mut |record, system, alone| {
            let category = match alone {
                Some(alone) => primary_category(alone),
                None if configured.contains(&record.source_folder_id) => "excluded_old_location",
                None => "excluded_removed_folder",
            };
            games.push((record.id, system.to_string(), category));
        },
    )
    .unwrap();
    println!("COUNTS_SECONDS\t{:.2}", started.elapsed().as_secs_f64());
    assert!(counts.is_consistent());
    assert_eq!(games.len(), counts.archive_records);
    let ids: BTreeSet<i64> = games.iter().map(|game| game.0).collect();
    assert_eq!(ids.len(), games.len(), "each record once");

    let categories: BTreeSet<&str> = games.iter().map(|game| game.2).collect();
    let mut table: BTreeMap<&str, BTreeMap<&str, usize>> = BTreeMap::new();
    for (_, system, category) in &games {
        for row in ["ALL", system.as_str()] {
            *table.entry(row).or_default().entry(category).or_insert(0) += 1;
        }
    }
    let names: Vec<&str> = categories.iter().copied().collect();
    println!("system\trecords\t{}", names.join("\t"));
    for (system, row) in &table {
        let cells: Vec<usize> = names
            .iter()
            .map(|c| row.get(c).copied().unwrap_or(0))
            .collect();
        // The library's own totals, not this list's: excluded records are the
        // ones it does not count as current games.
        let excluded: usize = row
            .iter()
            .filter(|(category, _)| category.starts_with("excluded_"))
            .map(|(_, count)| count)
            .sum();
        let records: usize = cells.iter().sum();
        let current = if *system == "ALL" {
            assert_eq!(records, counts.archive_records, "every record is listed");
            counts.all.current_games
        } else {
            counts.by_system.get(*system).map_or(0, |b| b.current_games)
        };
        assert_eq!(records - excluded, current, "{system} adds up");
        assert_eq!(row.get("unplaced"), None, "{system} has unplaced games");
        let cells: Vec<String> = cells.iter().map(usize::to_string).collect();
        println!("{system}\t{records}\t{}", cells.join("\t"));
    }
    let mut file = std::io::BufWriter::new(std::fs::File::create(&out).unwrap());
    for (id, system, category) in &games {
        writeln!(file, "{id}\t{system}\t{category}").unwrap();
    }
    file.flush().unwrap();
}

#[test]
fn pause_says_pausing_until_the_pass_and_the_count_have_really_stopped() {
    let mut state = State::default();
    let now = Instant::now();
    state.start_with(|cancel, _, _| {
        while !cancel.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(2));
        }
        Ok(AutoPassReport {
            held: Some(AutoPassHeld::Cancelled),
            ..AutoPassReport::default()
        })
    });
    state.start_counts(|stop| {
        while !stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(2));
        }
        Err("given up".into())
    });
    assert!(!state.pausing());
    state.stop_for_session();
    assert!(state.pausing());
    assert!(state.status_line().starts_with("Pausing"));
    let deadline = Instant::now() + Duration::from_secs(10);
    while state.pausing() {
        assert!(Instant::now() < deadline, "Pause never took effect");
        std::thread::sleep(Duration::from_millis(5));
        state.poll(now);
        state.poll_counts();
    }
    assert!(state.status_line().starts_with("Paused."));
    assert_eq!(
        state.counts_line(),
        None,
        "giving up is not shown as an error"
    );
    assert!(
        !state.counts_wanted(ready()),
        "nothing is read while paused"
    );
    state.resume(now);
    assert!(state.counts_wanted(ready()));
}

#[test]
fn a_persons_check_gives_up_a_count_under_way_and_the_count_starts_again_after_it() {
    let mut state = State::default();
    let now = Instant::now();
    state.start_counts(|stop| {
        while !stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(2));
        }
        Err("given up".into())
    });
    state.give_up_the_count_for_a_check();
    let deadline = Instant::now() + Duration::from_secs(10);
    while state.counts_receiver.is_some() {
        assert!(Instant::now() < deadline, "the count was never given up");
        std::thread::sleep(Duration::from_millis(5));
        state.poll(now);
        state.poll_counts();
    }
    assert_eq!(state.counts_line(), None, "giving up is not an error");
    let busy = Frame {
        others_busy: true,
        ..ready()
    };
    assert!(
        !state.counts_wanted(busy),
        "not while the person's check runs"
    );
    assert!(state.counts_wanted(ready()), "again once it has ended");
    // Nothing under way: nothing is given up.
    state.give_up_the_count_for_a_check();
}

#[test]
fn the_saved_figure_is_shown_only_for_the_library_state_it_was_counted_in() {
    let dir = tempfile::tempdir().unwrap();
    let (path, stamp) = (
        dir.path().join("count.json"),
        dir.path().join("count.state"),
    );
    let counts = CollectionCounts::default();
    assert!(
        load_last_count_at(&path, &stamp, Some(5)).is_none(),
        "none yet"
    );
    save_last_count_at(&counts, &path, &stamp, Some(5));
    assert!(load_last_count_at(&path, &stamp, Some(5)).is_some());
    assert!(
        load_last_count_at(&path, &stamp, Some(6)).is_none(),
        "the library was written to since (a relink, a pass): counting again"
    );
    assert!(
        load_last_count_at(&path, &stamp, None).is_none(),
        "a library whose state cannot be read is never taken as unchanged"
    );
    // A later count that cannot be stamped leaves no stamp behind.
    save_last_count_at(&counts, &path, &stamp, None);
    assert!(load_last_count_at(&path, &stamp, Some(5)).is_none());
}

#[test]
fn a_profile_that_has_not_scanned_is_not_a_problem_but_a_lost_library_is() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("library.sqlite3");
    let error = "database error: library database does not exist at /x/library.sqlite3";
    assert!(never_scanned_at(error, &database));
    // Any other error stays an error.
    assert!(!never_scanned_at("database error: disk is full", &database));
    // A library that may have existed keeps the warning.
    std::fs::write(dir.path().join("library.sqlite3-wal"), b"x").unwrap();
    assert!(!never_scanned_at(error, &database));
}

#[test]
fn nothing_scanned_goes_away_once_a_count_or_a_pass_succeeds() {
    let now = Instant::now();
    let mut state = State {
        nothing_scanned: true,
        ..State::default()
    };
    assert!(state.status_line().starts_with("Nothing is scanned yet"));
    let part = state.status_part();
    assert!(!part.updating, "nothing is on its way");
    assert_eq!(part.games.map(|games| games.games), Some(0));
    state.start_counts(|_| Ok(CollectionCounts::default()));
    let deadline = Instant::now() + Duration::from_secs(10);
    while state.nothing_scanned {
        assert!(Instant::now() < deadline, "a good count never cleared it");
        std::thread::sleep(Duration::from_millis(5));
        state.poll_counts();
    }
    assert!(!state.status_line().starts_with("Nothing is scanned yet"));

    let mut pass = State {
        nothing_scanned: true,
        ..State::default()
    };
    pass.finish(now, Ok(AutoPassReport::default()));
    assert!(!pass.nothing_scanned);
    assert!(!pass.status_line().starts_with("Nothing is scanned yet"));
}

#[test]
fn an_update_of_the_catalogues_is_followed_up_without_being_asked() {
    let changed = CollectionCounts {
        catalogues_changed: true,
        ..Default::default()
    };
    let mut state = State::default();
    state.start_counts(|_| Ok(changed));
    assert!(!state.counts_stale);
    let deadline = Instant::now() + Duration::from_secs(10);
    while state.counts.is_none() {
        assert!(Instant::now() < deadline, "the count never arrived");
        std::thread::sleep(Duration::from_millis(5));
        state.poll_counts();
    }
    assert!(state.counts_stale, "counted again by itself");
    assert!(state.counts_error.is_none());

    let now = Instant::now();
    let mut pass = State::default();
    let report = AutoPassReport {
        catalogues_changed: true,
        ..Default::default()
    };
    pass.finish(now, Ok(report));
    assert!(pass.due.is_some(), "another pass follows by itself");
    assert!(pass.counts_stale && pass.problem.is_none());
}

/// Undo in the catalogue page, seen from here: the catalogues change at once,
/// the count that fits them arrives late.
#[test]
fn a_count_begun_before_the_catalogues_changed_does_not_settle_them() {
    let arrives = |state: &mut State| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while state.counts_receiver.is_some() {
            assert!(Instant::now() < deadline, "the count never arrived");
            std::thread::sleep(Duration::from_millis(5));
            state.poll_counts();
        }
    };
    let mut state = State::default();
    let part = state.status_part();
    assert!(part.lists_last_known, "nothing is counted yet");
    assert!(!part.lists_outdated, "the catalogues are the same");
    state.note_lists(Some(1));
    state.start_counts(|_| Ok(CollectionCounts::default()));
    arrives(&mut state);
    assert!(!state.status_part().lists_outdated);
    assert!(!state.status_part().lists_last_known);
    // The same catalogues, or a page that has not counted them: no change.
    state.note_lists(None);
    state.note_lists(Some(1));
    assert!(!state.status_part().lists_outdated && !state.counts_stale);

    let (answer, late) = std::sync::mpsc::channel::<()>();
    state.start_counts(move |_| {
        let _ = late.recv();
        Ok(CollectionCounts::default())
    });
    state.note_lists(Some(2));
    assert!(state.status_part().lists_outdated);
    assert!(state.status_part().updating);
    answer.send(()).unwrap();
    arrives(&mut state);
    assert!(
        state.status_part().lists_outdated,
        "that count began before the change"
    );
    assert!(state.counts_stale, "counted again by itself");
    state.start_counts(|_| Ok(CollectionCounts::default()));
    arrives(&mut state);
    assert!(!state.status_part().lists_outdated);

    // The library is loaded again, with the same catalogues.
    let frame = |loading| Frame {
        ready: true,
        loading,
        others_busy: false,
        gaming: false,
    };
    let now = Instant::now();
    for loading in [false, true, false] {
        state.note_library(now, frame(loading));
    }
    let part = state.status_part();
    assert!(part.lists_last_known && !part.lists_outdated);
    state.start_counts(|_| Ok(CollectionCounts::default()));
    arrives(&mut state);
    assert!(!state.status_part().lists_last_known);
}

/// Counting and planning both look at every game: at a start only the count
/// does, and the first pass follows by itself, whether the count worked or not.
#[test]
fn the_first_pass_waits_for_the_first_count() {
    for fails in [false, true] {
        let begun = Instant::now();
        let mut state = State::default();
        assert!(state.count_due(begun, ready()).is_some());
        let later = begun + FIRST_DELAY;
        let (release, held) = mpsc::channel::<()>();
        state.start_counts(move |_| {
            let _ = held.recv();
            if fails {
                return Err("could not be counted".into());
            }
            Ok(CollectionCounts::default())
        });
        assert!(!state.tick(later, ready()), "the count comes first");
        assert!(state.status_line().starts_with("Counting your games first"));
        assert!(state.wake_after(later).is_some(), "looked at again");
        // The games on network storage are not in the count's plan.
        state.include_remote = true;
        assert!(state.tick(later, ready()));
        state.include_remote = false;

        release.send(()).unwrap();
        while state.counts_receiver.is_some() {
            assert!(begun.elapsed() < Duration::from_secs(30), "never counted");
            std::thread::sleep(Duration::from_millis(5));
            state.poll_counts();
        }
        assert!(state.tick(later, ready()), "then the pass, by itself");
    }
}

/// A count on storage that does not answer never ends, not even when it is
/// paused. The first pass waits as long as the count gets on, however long that
/// takes, and starts by itself once it has stood still.
#[test]
fn a_first_count_that_is_stuck_does_not_hold_the_first_pass_back() {
    for paused in [false, true] {
        let begun = Instant::now();
        let mut state = State::default();
        assert!(state.count_due(begun, ready()).is_some());
        let (_never_sent, held) = mpsc::channel::<()>();
        state.start_counts(move |_| {
            let _ = held.recv();
            Err("the storage answered after all".into())
        });
        let mut now = begun + FIRST_DELAY;
        for _ in 0..5 {
            assert!(!state.tick(now, ready()), "it gets on: worth waiting for");
            state.counts_progress.fetch_add(1, Ordering::Relaxed);
            now += COUNT_STANDS_STILL;
        }
        assert!(!state.tick(now, ready()));
        if paused {
            state.stop_for_session();
            assert!(!state.tick(now, ready()));
            state.resume(now);
        }
        let almost = now + COUNT_STANDS_STILL - Duration::from_millis(1);
        assert!(!state.tick(almost, ready()));
        assert!(state.wake_after(almost).is_some(), "looked at by itself");
        assert_eq!(state.status_part().count_at, Some(CountAt::LookedAt(5)));
        assert!(state.tick(now + COUNT_STANDS_STILL, ready()));
        assert!(state.counts_receiver.is_some(), "still stuck");
        assert_eq!(state.status_part().count_at, Some(CountAt::StandsStill));
    }
}

/// One frame as the window does it: first the count, then the pass.
fn frame_with_count(state: &mut State, now: Instant, frame: Frame, begun: &Arc<AtomicU64>) -> bool {
    state.poll_counts();
    if let Some(hand_over) = state.count_due(now, frame) {
        begun.fetch_add(1, Ordering::Relaxed);
        state.start_counts(move |_| {
            if let Some((plans, generation)) = hand_over {
                plans
                    .lock()
                    .unwrap()
                    .offer(Some(PlannedGames::default()), generation);
            }
            Ok(CollectionCounts::default())
        });
    }
    state.tick(now, frame)
}

/// Runs frames until the count under way has been taken in.
fn until_counted(state: &mut State, now: Instant, begun: &Arc<AtomicU64>) -> bool {
    let deadline = Instant::now() + Duration::from_secs(30);
    while state.counts_receiver.is_some() {
        assert!(Instant::now() < deadline, "never counted");
        std::thread::sleep(Duration::from_millis(5));
        if frame_with_count(state, now, ready(), begun) {
            return true;
        }
    }
    false
}

/// The library loads, is counted once, and the first pass uses that plan: the
/// end of the first load is not a reload that makes the count out of date.
#[test]
fn a_start_counts_once_and_its_plan_reaches_the_first_pass() {
    let loading = Frame {
        loading: true,
        ..Default::default()
    };
    let begun = Arc::new(AtomicU64::new(0));
    let mut state = State::default();
    let t0 = Instant::now();
    frame_with_count(&mut state, t0, loading, &begun);
    assert_eq!(begun.load(Ordering::Relaxed), 0);
    assert!(!frame_with_count(&mut state, t0, ready(), &begun));
    assert!(!state.counts_stale, "the count that just began is current");
    assert!(!until_counted(&mut state, t0, &begun));
    assert!(state.plans.lock().unwrap().counted.is_some());
    let later = t0 + FIRST_DELAY;
    assert!(frame_with_count(&mut state, later, ready(), &begun));
    assert_eq!(begun.load(Ordering::Relaxed), 1, "one count");
}

/// The library is read again while the first count still waits to begin: the
/// count reads the new library, and its plan holds.
#[test]
fn a_reload_before_the_first_count_does_not_make_its_plan_too_old() {
    let begun = Arc::new(AtomicU64::new(0));
    let mut state = State::default();
    let t0 = Instant::now();
    let busy = Frame {
        others_busy: true,
        ..ready()
    };
    frame_with_count(&mut state, t0, busy, &begun);
    let reload = Frame {
        loading: true,
        ..busy
    };
    frame_with_count(&mut state, t0, reload, &begun);
    assert_eq!(begun.load(Ordering::Relaxed), 0);
    frame_with_count(&mut state, t0, ready(), &begun);
    assert!(!until_counted(&mut state, t0, &begun));
    assert!(state.plans.lock().unwrap().counted.is_some());
    assert!(!state.counts_stale);
    assert_eq!(begun.load(Ordering::Relaxed), 1);
}

/// Identification is off when the first count begins, so that count makes no
/// plan: switched on meanwhile, the pass has nothing to wait for.
#[test]
fn a_count_that_makes_no_plan_is_not_waited_for() {
    let now = Instant::now();
    let mut state = State::default();
    state.set_enabled(false, now);
    let hand_over = state.count_due(now, ready());
    assert!(matches!(hand_over, Some(None)));
    let (_never_sent, held) = mpsc::channel::<()>();
    state.start_counts(move |_| {
        let _ = held.recv();
        Ok(CollectionCounts::default())
    });
    assert!(!state.tick(now, ready()));
    state.set_enabled(true, now);
    assert!(state.tick(now, ready()));
    assert!(state.counts_receiver.is_some(), "still counting");
}

/// The library is read again during the first count: its plan does not hold,
/// and the pass waits for the count which follows. Once: a library that is
/// read again and again does not hold it back for good.
#[test]
fn a_reload_during_the_first_count_makes_the_pass_wait_for_the_next_one() {
    let mut state = State::default();
    let t0 = Instant::now();
    let later = t0 + FIRST_DELAY * 2;
    let reload = Frame {
        loading: true,
        ..ready()
    };
    let count = |state: &mut State, now: Instant| {
        let hand_over = state.count_due(now, ready()).expect("a count is due");
        let (release, held) = mpsc::channel::<()>();
        let plans = hand_over.is_some();
        state.start_counts(move |_| {
            let _ = held.recv();
            if let Some((plans, generation)) = hand_over {
                plans
                    .lock()
                    .unwrap()
                    .offer(Some(PlannedGames::default()), generation);
            }
            Ok(CollectionCounts::default())
        });
        (release, plans)
    };
    let end = |state: &mut State, release: mpsc::Sender<()>| {
        release.send(()).unwrap();
        while state.counts_receiver.is_some() {
            assert!(t0.elapsed() < Duration::from_secs(30), "never counted");
            std::thread::sleep(Duration::from_millis(5));
            state.poll_counts();
        }
    };
    let (release, plans) = count(&mut state, t0);
    assert!(plans);
    state.tick(t0, reload);
    assert!(!state.tick(later, ready()), "the count goes on");
    end(&mut state, release);
    assert!(state.plans.lock().unwrap().counted.is_none(), "too old");
    assert!(state.counts_stale);

    let (release, plans) = count(&mut state, later);
    assert!(plans);
    let due = later + FIRST_DELAY;
    assert!(!state.tick(due, ready()), "its plan is waited for");
    state.tick(due, reload);
    state.tick(due, ready());
    end(&mut state, release);

    let (_never_sent, plans) = count(&mut state, due);
    assert!(!plans, "not a third time");
    assert!(state.tick(due + FIRST_DELAY, ready()));
}

/// Begins the count that is due; it ends when it is paused or released. Says
/// whether it makes a plan.
fn begin_count(state: &mut State, now: Instant) -> (mpsc::Sender<()>, bool) {
    let hand_over = state.count_due(now, ready()).expect("a count is due");
    let (release, held) = mpsc::channel::<()>();
    let plans = hand_over.is_some();
    state.start_counts(move |stop| {
        while held.try_recv() == Err(mpsc::TryRecvError::Empty) {
            if stop.load(Ordering::Relaxed) {
                return Err("given up".into());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        if let Some((plans, generation)) = hand_over {
            plans
                .lock()
                .unwrap()
                .offer(Some(PlannedGames::default()), generation);
        }
        Ok(CollectionCounts::default())
    });
    (release, plans)
}

fn until_count_ended(state: &mut State) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while state.counts_receiver.is_some() {
        assert!(Instant::now() < deadline, "the count never ended");
        std::thread::sleep(Duration::from_millis(5));
        state.poll_counts();
    }
}

/// Every Pause gives the count up. The pass waits for the one that follows the
/// first Resume, and for none after that.
#[test]
fn paused_and_resumed_twice_the_pass_no_longer_waits_for_a_count() {
    let mut state = State::default();
    let now = Instant::now();
    for _ in 0..2 {
        let (_release, plans) = begin_count(&mut state, now);
        assert!(plans);
        assert!(!state.tick(now + FIRST_DELAY, ready()));
        state.stop_for_session();
        until_count_ended(&mut state);
        assert!(!state.tick(now + FIRST_DELAY, ready()), "paused");
        state.resume(now);
    }
    let (_release, plans) = begin_count(&mut state, now);
    assert!(!plans);
    assert!(state.tick(now + FIRST_DELAY, ready()));
}

/// Switching network storage on and off again leaves the games as they were,
/// but the plan was dropped: the pass uses that of the next count.
#[test]
fn network_storage_on_and_off_during_the_first_count_uses_the_next_plan() {
    let mut state = State::default();
    let now = Instant::now();
    let (release, plans) = begin_count(&mut state, now);
    assert!(plans);
    state.set_include_remote(true, now);
    state.set_include_remote(false, now);
    assert!(!state.tick(now, ready()), "the count goes on");
    release.send(()).unwrap();
    until_count_ended(&mut state);
    assert!(state.plans.lock().unwrap().counted.is_none(), "too old");

    let (release, plans) = begin_count(&mut state, now);
    assert!(plans);
    assert!(!state.tick(now, ready()));
    release.send(()).unwrap();
    until_count_ended(&mut state);
    assert!(state.plans.lock().unwrap().counted.is_some());
    assert!(state.tick(now, ready()));
}

/// The plan of the second count does reach the pass when nothing else is read
/// again, and the pass does not run beside that count.
#[test]
fn the_plan_of_the_second_count_reaches_the_first_pass() {
    let begun = Arc::new(AtomicU64::new(0));
    let mut state = State::default();
    let t0 = Instant::now();
    assert!(!frame_with_count(&mut state, t0, ready(), &begun));
    let reload = Frame {
        loading: true,
        ..ready()
    };
    state.tick(t0, reload);
    state.tick(t0, ready());
    let later = t0 + FIRST_DELAY;
    let deadline = Instant::now() + Duration::from_secs(30);
    while !frame_with_count(&mut state, later, ready(), &begun) {
        assert!(Instant::now() < deadline, "no pass");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(begun.load(Ordering::Relaxed), 2);
    assert!(state.counts_receiver.is_none(), "not beside a count");
    assert!(state.plans.lock().unwrap().counted.is_some());
}

/// A plan that was made with other settings, or that no pass will use, is
/// not kept.
#[test]
fn switching_off_or_moving_a_list_to_a_system_drops_the_plan_of_the_count() {
    let now = Instant::now();
    let mut state = State::default();
    let offer = |state: &State| {
        let mut plans = state.plans.lock().unwrap();
        let generation = plans.generation;
        plans.offer(Some(PlannedGames::default()), generation);
        plans.counted.is_some()
    };
    assert!(offer(&state));
    state.note_extras_answer("list", "NES", Ok("Saved".into()));
    assert!(state.plans.lock().unwrap().counted.is_none());
    assert!(offer(&state));
    state.set_enabled(false, now);
    assert!(state.plans.lock().unwrap().counted.is_none());
    assert!(!offer(&state), "nor one that arrives while it is off");
    state.set_enabled(true, now);
    assert!(offer(&state));
}

/// A count that ends after the pass began hands nothing over: the pass may
/// have read those games already.
#[test]
fn a_late_plan_of_a_count_is_not_kept() {
    let mut kept = KeptPlans::default();
    let count_began = kept.generation;
    kept.offer(Some(PlannedGames::default()), count_began);
    assert!(kept.counted.is_some(), "in time for the first pass");
    let (_, pass) = kept.take();
    kept.offer(Some(PlannedGames::default()), count_began);
    assert!(kept.counted.is_none(), "too late");
    kept.put_back(Some(AutoPassPlans::default()), pass);
    assert!(kept.is_kept(), "the pass itself still keeps its own");
}

#[test]
fn the_person_can_identify_beside_a_running_game_until_it_ends() {
    let now = Instant::now();
    let mut state = State::default();
    state.tick(now, ready());
    let playing = Frame {
        gaming: true,
        ..ready()
    };
    state.note_gaming(Some("Ico (PCSX2)".into()));
    let later = now + FIRST_DELAY + Duration::from_secs(1);
    assert!(!state.tick(later, playing));
    assert_eq!(state.held_by_game(), Some("Ico (PCSX2)"));

    state.identify_anyway(later);
    assert!(state.tick(later, playing), "starts beside the game");
    assert_eq!(state.held_by_game(), None);
    assert!(state.counts_wanted(playing));

    // Another game is another choice.
    state.ask(later);
    state.note_gaming(Some("Hades (Steam)".into()));
    assert!(!state.tick(later, playing));
    assert_eq!(state.held_by_game(), Some("Hades (Steam)"));
    // And it carries on by itself once that one has ended.
    state.note_gaming(None);
    assert!(state.tick(later, ready()));
}

/// r15 (owner: "Support a manual gaming mode where automatic detection is
/// unavailable"): the switch holds identification exactly like a game that
/// was found, says plainly that it is on, offers no "identify anyway", and
/// identification carries on by itself when it is switched off.
#[test]
fn gaming_mode_holds_identification_like_a_game_until_it_is_switched_off() {
    let now = Instant::now();
    let mut state = State::default();
    state.tick(now, ready());
    let later = now + FIRST_DELAY + Duration::from_secs(1);
    assert!(!state.in_gaming_mode());

    let four_hours = gaming_mode_choices()[2].1;
    state.set_gaming_mode(Some(four_hours), later);
    assert!(state.in_gaming_mode());
    assert!(!state.free_of_games(), "the catalogue update waits too");
    let playing = Frame {
        gaming: true,
        ..ready()
    };
    assert!(!state.tick(later, playing));
    let line = state.status_line();
    assert!(
        line.starts_with(
            "Paused because gaming mode is on (you switched it on; it ends by itself in 4 h)"
        ),
        "{line}"
    );
    let hold = state.status_part().hold.expect("held");
    assert_eq!(hold.step(), None, "ended by its own switch only");
    state.identify_anyway(later);
    assert!(!state.tick(later, playing), "not beside gaming mode");

    state.set_gaming_mode(None, later);
    assert!(!state.in_gaming_mode());
    // With no end, when that is what was chosen.
    let until_off = gaming_mode_choices()[3];
    assert_eq!(until_off.0, "Until I switch it off");
    state.set_gaming_mode(Some(until_off.1), later);
    assert!(
        state
            .status_line()
            .contains("it stays on until you switch it off"),
        "{}",
        state.status_line()
    );
    state.set_gaming_mode(None, later);
    assert!(state.free_of_games());
    assert!(state.tick(later, ready()), "carries on by itself");
}

/// The header offers gaming mode also while EmuWiz itself found a reason to
/// wait, says that reason beside it, and uses no mark the font lacks.
#[test]
fn the_header_offers_gaming_mode_while_a_stream_or_a_game_pauses_the_work() {
    fn texts(shape: &egui::Shape, out: &mut Vec<String>) {
        match shape {
            egui::Shape::Text(text) => out.push(text.galley.text().to_owned()),
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| texts(shape, out)),
            _ => {}
        }
    }
    let drawn = |activity: Option<String>| {
        let mut state = State::default();
        state.note_gaming(activity);
        let context = egui::Context::default();
        let output = context.run(egui::RawInput::default(), |context| {
            egui::CentralPanel::default().show(context, |ui| {
                state.gaming_mode_control(ui, Instant::now());
            });
        });
        let mut out = Vec::new();
        for clipped in &output.shapes {
            texts(&clipped.shape, &mut out);
        }
        assert!(out.iter().all(|text| !text.contains('●')), "{out:?}");
        out
    };
    use archivefs_core::dat::gaming_guard::{BUSY_STREAM, gaming_mode_words};
    assert_eq!(drawn(None), [GAMING_MODE_ON]);
    assert_eq!(
        drawn(Some(BUSY_STREAM.into())),
        [GAMING_MODE_ON, PAUSED_BUSY]
    );
    assert_eq!(drawn(Some("Sonic".into())), [GAMING_MODE_ON, PAUSED_GAME]);
    let on = drawn(Some(gaming_mode_words(gaming_mode_choices()[0].1)));
    assert_eq!(on, [GAMING_MODE_OFF, "Gaming mode on · 1 h left"]);
}

#[test]
fn the_shared_status_says_why_identification_waits() {
    let now = Instant::now();
    let mut state = State::default();
    assert_eq!(state.status_part().hold, None);
    state.waiting_for_other_work = true;
    assert_eq!(state.status_part().hold, Some(HoldReason::OtherLibraryWork));
    state.note_gaming(Some("Sonic".into()));
    assert_eq!(
        state.status_part().hold,
        Some(HoldReason::GameRunning {
            game: "Sonic".into()
        })
    );
    state.identify_anyway(now);
    assert_ne!(
        state.status_part().hold,
        Some(HoldReason::GameRunning {
            game: "Sonic".into()
        })
    );
    state.stop_for_session();
    assert_eq!(state.status_part().hold, Some(HoldReason::PausedByYou));
    state.set_enabled(false, now);
    assert_eq!(state.status_part().hold, Some(HoldReason::SwitchedOff));
    assert!(
        state.status_part().games.is_none(),
        "not counted is no zero"
    );
}

#[test]
fn a_look_for_a_running_game_that_hangs_holds_nothing_up() {
    let now = Instant::now();
    let mut state = State::default();
    state.note_gaming(Some("Sonic".into()));
    let (release, held) = mpsc::channel::<()>();
    let begun = Instant::now();
    state.look_for_game(now, move || {
        let _ = held.recv();
        None
    });
    // The last answer stands, and no second look is started beside it.
    state.look_for_game(now + GAMING_LOOK * 2, || panic!("a second look"));
    assert!(begun.elapsed() < Duration::from_secs(5));
    assert_eq!(state.gaming.as_deref(), Some("Sonic"));
    release.send(()).unwrap();
    while state.gaming.is_some() {
        assert!(begun.elapsed() < Duration::from_secs(30), "never answered");
        std::thread::sleep(Duration::from_millis(5));
        state.look_for_game(now, || None);
    }
}

#[test]
fn the_first_count_does_not_wait_for_identification_and_the_last_one_is_shown() {
    let now = Instant::now();
    let mut state = State::default();
    let last = LastCount {
        games: GameCounts {
            games: 20,
            verified: 15,
            ..Default::default()
        },
        ..Default::default()
    };
    let known = last.clone();
    state.read_last_count(move || Some(known));
    let begun = Instant::now();
    while state.status_counts.is_none() {
        assert!(begun.elapsed() < Duration::from_secs(30), "never read");
        std::thread::sleep(Duration::from_millis(5));
        state.poll_counts();
    }
    let part = state.status_part();
    assert_eq!(part.games.unwrap().verified, 15);
    assert!(part.updating && part.last_known);
    state.note_gaming(Some("Sonic".into()));
    let part = state.status_part();
    assert!(part.waits_for_game && part.last_known && !part.updating);
    state.note_gaming(None);

    let (release, held) = mpsc::channel::<()>();
    state.start_with(move |_, _, _| {
        let _ = held.recv();
        Ok(AutoPassReport::default())
    });
    assert!(state.busy());
    assert!(state.counts_wanted(ready()), "beside identification");
    state.start_counts(|_| Ok(CollectionCounts::default()));
    while state.counts.is_none() {
        assert!(begun.elapsed() < Duration::from_secs(30), "never counted");
        std::thread::sleep(Duration::from_millis(5));
        state.poll_counts();
    }
    assert!(!state.status_part().updating && !state.status_part().last_known);
    // Later counts wait for it again.
    state.count_again();
    assert!(!state.counts_wanted(ready()));
    release.send(()).unwrap();
    while state.busy() {
        std::thread::sleep(Duration::from_millis(5));
        state.poll(now);
    }
    assert!(state.counts_wanted(ready()));
}

#[test]
fn a_count_made_while_a_save_holds_the_library_is_not_an_unreadable_library() {
    use archivefs_core::dat::collection_counts::STILL_BEING_UPDATED;
    let mut state = State::default();
    state.start_counts(|_| Err(STILL_BEING_UPDATED.to_string()));
    let deadline = Instant::now() + Duration::from_secs(10);
    while state.counts_receiver.is_some() {
        assert!(Instant::now() < deadline, "the count never answered");
        std::thread::sleep(Duration::from_millis(5));
        state.poll_counts();
    }
    assert!(
        state.counts_error.is_none(),
        "not 'the library cannot be read'"
    );
    assert!(state.counts_stale, "counted again by itself");
}

/// A damaged file of name choices is not "the library cannot be read": the
/// page says which file it is and what to do.
#[test]
fn a_damaged_file_of_name_choices_is_said_as_it_is() {
    use archivefs_core::CHOICES_DAMAGED;
    let mut state = State {
        counts_error: Some(format!("database: {CHOICES_DAMAGED} Move it away.")),
        ..State::default()
    };
    let said = state.counts_line().unwrap();
    assert_eq!(said, format!("{CHOICES_DAMAGED} Move it away."));
    state.counts_error = Some("the drive is away".into());
    assert_eq!(state.counts_line().as_deref(), Some(LIBRARY_AWAY));
}

#[test]
fn a_closed_gate_names_the_process_in_the_way_so_it_can_be_found_and_closed() {
    let hidden = "another copy of EmuWiz seems to be running (PID 4900061, \"emuwiz-gui\", command line unreadable) and EmuWiz cannot look inside it. Close that EmuWiz window or terminal copy, then try again. Organising, renaming and Undo are disabled until then. Nothing was changed";
    let shown = gate_plain_text(hidden).unwrap();
    assert!(shown.contains("(process 4900061"), "{shown}");
    assert!(shown.starts_with("Another copy of EmuWiz seems to be running"));
    assert!(!shown.contains("command line"));
    let older = "another EmuWiz that could write to this library's folders is running: /home/user/emuwiz (PID 4900062). It could rewrite Undo records while they are being saved, so organising, renaming and Undo are disabled here until it is closed. Nothing was changed";
    assert!(gate_plain_text(older).unwrap().contains("(process 4900062"));
    // Wording that names no process keeps the old plain sentence.
    let none = "another copy of EmuWiz seems to be running";
    assert!(!gate_plain_text(none).unwrap().contains("process "));
}

/// A count that carried saved results to the installed lists' ids tells the
/// pages that read results: one that was opened before reads them again.
#[test]
fn results_moved_by_a_count_are_news_to_a_page_once() {
    let mut state = State::default();
    assert!(!state.take_results_moved());
    state
        .results_moved_flag()
        .store(true, std::sync::atomic::Ordering::Relaxed);
    // A saving pass and moved results are different news.
    assert!(!state.take_set_saved());
    assert!(state.take_results_moved());
    assert!(!state.take_results_moved());
}

/// The window says the earlier checks are being carried over until the start's
/// count has reported, or ended, or stopped for a pause, or waited long enough.
#[test]
fn the_start_is_carrying_checks_over_until_its_count_has_reported() {
    let mut state = State::default();
    // A test has no start to wait for.
    assert!(!state.carrying_over());
    state
        .relink_reported
        .store(false, std::sync::atomic::Ordering::Relaxed);
    assert!(state.carrying_over());
    // The early step starts once, as soon as the window is ready, whether or
    // not identification is on and before any count.
    assert!(!state.relink_due(false));
    assert!(state.relink_due(true));
    assert!(!state.relink_due(true));
    state
        .relink_reported
        .store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(!state.carrying_over());
}

/// Another page reloads the library again and again while a person works. A
/// reload that finds the library files, the lists and the network opt-in as
/// the last count saw them changes nothing the count or the plans read: it must
/// not discard the count (a whole recount reads gigabytes) or the plans. A
/// reload after something was written does.
#[test]
fn a_reload_that_finds_what_the_last_count_read_does_not_count_again() {
    fn files() -> Option<u64> {
        Some(COUNTED_FILES.load(Ordering::SeqCst))
    }
    static COUNTED_FILES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(5);
    let mut state = State {
        library_state: files,
        ..State::default()
    };
    let t0 = Instant::now();
    state.tick(t0, ready());
    state.start_counts(|_| Ok(CollectionCounts::default()));
    let deadline = Instant::now() + Duration::from_secs(10);
    while state.counts_receiver.is_some() {
        assert!(Instant::now() < deadline, "the count never ended");
        std::thread::sleep(Duration::from_millis(5));
        state.poll_counts();
    }
    assert!(!state.counts_stale, "a finished count holds");
    let loading = Frame {
        loading: true,
        ..ready()
    };
    let loaded = state.library_loaded;
    // Two reloads in a row, nothing written in between: the count holds.
    for step in 1..=2u32 {
        let t = t0 + FIRST_DELAY * (50 * step);
        state.tick(t, loading);
        state.tick(t, ready());
        assert!(!state.counts_stale, "reload {step} found the same files");
        assert_eq!(state.library_loaded, loaded, "reload {step}");
    }
    // Storage that was away answers again. Nothing was written, but its games
    // were counted as out of reach: they are counted anew.
    state.storage_came_back();
    let t = t0 + FIRST_DELAY * 150;
    state.tick(t, loading);
    state.tick(t, ready());
    assert!(state.counts_stale);
    assert_eq!(state.library_loaded, loaded + 1);
    state.start_counts(|_| Ok(CollectionCounts::default()));
    let deadline = Instant::now() + Duration::from_secs(10);
    while state.counts_receiver.is_some() {
        assert!(Instant::now() < deadline, "the count never ended");
        std::thread::sleep(Duration::from_millis(5));
        state.poll_counts();
    }
    assert!(!state.counts_stale, "counted once for it");
    // Something wrote to the library: now it is counted again.
    COUNTED_FILES.store(6, Ordering::SeqCst);
    let t = t0 + FIRST_DELAY * 200;
    state.tick(t, loading);
    state.tick(t, ready());
    assert!(state.counts_stale);
    assert_eq!(state.library_loaded, loaded + 2);
}

/// Pages that follow the count (Rename Games' unnamed rows) are told once per
/// finished count, not every frame and not before it ends.
#[test]
fn a_finished_count_is_told_to_the_pages_once() {
    let mut state = State::default();
    assert!(!state.take_count_arrived(), "no count yet");
    state.start_counts(|_| Ok(CollectionCounts::default()));
    assert!(!state.take_count_arrived(), "not before it ends");
    let deadline = Instant::now() + Duration::from_secs(10);
    while state.counts_receiver.is_some() {
        assert!(Instant::now() < deadline, "the count never ended");
        std::thread::sleep(Duration::from_millis(5));
        state.poll_counts();
    }
    assert!(state.take_count_arrived(), "told when it ended");
    assert!(!state.take_count_arrived(), "once");
}

/// Owner r9: a count ran 82 s, then a quiet reload (folder names) that
/// changed nothing it reads threw it away and it started again. A reload that
/// finds the library files, lists and settings as they were when the running
/// count began lets it run on; one after a write stops it holding.
#[test]
fn a_reload_during_a_count_that_changes_nothing_lets_it_run_on() {
    fn files() -> Option<u64> {
        Some(RUNNING_FILES.load(Ordering::SeqCst))
    }
    static RUNNING_FILES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(7);
    let mut state = State {
        library_state: files,
        ..State::default()
    };
    let t0 = Instant::now();
    state.tick(t0, ready());
    let (release, wait) = std::sync::mpsc::channel::<()>();
    state.start_counts(move |_| {
        let _ = wait.recv();
        Ok(CollectionCounts::default())
    });
    let loading = Frame {
        loading: true,
        ..ready()
    };
    let loaded = state.library_loaded;
    let t = t0 + FIRST_DELAY * 50;
    state.tick(t, loading);
    state.tick(t, ready());
    assert!(!state.counts_stale, "the running count still holds");
    assert!(state.counts_receiver.is_some(), "and runs on");
    assert_eq!(state.library_loaded, loaded);
    // Something wrote to the library meanwhile: the count no longer holds.
    RUNNING_FILES.store(8, Ordering::SeqCst);
    let t = t0 + FIRST_DELAY * 100;
    state.tick(t, loading);
    state.tick(t, ready());
    assert!(state.counts_stale);
    assert_eq!(state.library_loaded, loaded + 1);
    let _ = release.send(());
}

#[test]
fn counting_the_collection_counts_as_running_work_unless_paused() {
    let mut state = State::default();
    assert!(!state.counting_now());
    let (_sender, receiver) = std::sync::mpsc::channel();
    state.counts_receiver = Some(receiver);
    assert!(state.counting_now());
    state.stopped_for_session = true;
    assert!(!state.counting_now());
}

/// While a rename runs, identification says it is waiting for the rename,
/// on its card and in the shared list of running work, never an unexplained
/// zero.
#[test]
fn identification_waiting_for_a_rename_says_so() {
    let mut state = State::default();
    assert_eq!(state.waiting_line(), None);
    state.waiting_for_other_work = true;
    state.note_other_work(Some("a rename"));
    assert_eq!(
        state.waiting_line().as_deref(),
        Some("Identifying games waits for a rename to finish")
    );
    let card = state.status_line();
    assert!(card.starts_with("Waiting for a rename to finish"), "{card}");
    state.note_other_work(None);
    assert_eq!(
        state.waiting_line().as_deref(),
        Some("Identifying games waits for other library work to finish")
    );
    state.stop_for_session();
    assert_eq!(
        state.waiting_line(),
        None,
        "paused by the person: not waiting"
    );
}

/// r13: a pass whose reads did not answer in time (a slow or
/// sleeping drive) is followed later, with a longer wait each time, and the
/// card says why without calling anything missing; a pass that reads
/// normally again goes back to the short wait.
#[test]
fn a_drive_that_does_not_answer_is_asked_again_later_each_time() {
    use archivefs_core::dat::reaudit::ReauditNote;
    fn slow(games: usize) -> AutoPassReport {
        let mut slow = report(1, 1, 50);
        slow.recheck.as_mut().unwrap().not_checked = (0..games)
            .map(|i| ReauditNote {
                archive_id: i as i64,
                source_id: "gb".into(),
                path: format!("/drive/{i}.gb").into(),
                reason: "Could not read content: opening it took too long (tried 2 times)".into(),
            })
            .collect();
        slow
    }
    let mut state = State::default();
    let t0 = Instant::now();
    state.tick(t0, ready());
    run(&mut state, t0, |_, _, _| Ok(slow(3)));
    assert!(!state.tick(t0 + NEXT_PASS, ready()));
    let first = archivefs_core::storage_state::Backoff::FIRST * 2;
    assert!(state.tick(t0 + first, ready()));
    let line = state.status_line();
    assert!(line.contains("did not answer in time"), "{line}");
    assert!(line.contains("Nothing is marked missing"), "{line}");
    run(&mut state, t0, |_, _, _| Ok(slow(2)));
    assert!(!state.tick(t0 + first, ready()));
    assert!(state.tick(t0 + first * 2, ready()));
    run(&mut state, t0, |_, _, _| Ok(report(5, 5, 40)));
    assert!(state.tick(t0 + NEXT_PASS, ready()));
}

/// r14 (owner: "Yield to gaming ... Resume automatically when resources
/// become available"): a game started while a pass runs stops that pass at
/// its next check, the finished set is kept, nothing starts while the game
/// runs, and it carries on by itself once the game has closed, no click.
#[test]
fn a_game_started_during_a_pass_stops_it_and_it_carries_on_after_the_game() {
    let mut state = State::default();
    let t0 = Instant::now();
    state.tick(t0, ready());
    let (go, wait) = mpsc::channel::<()>();
    state.start_with(move |cancel, _, _| {
        wait.recv().unwrap();
        assert!(cancel.load(Ordering::Relaxed), "the pass was asked to stop");
        Ok(AutoPassReport {
            held: Some(AutoPassHeld::Cancelled),
            ..report(2, 2, 40)
        })
    });
    state.gaming = Some("retroarch".into());
    let playing = Frame {
        gaming: true,
        ..ready()
    };
    let now = t0 + FIRST_DELAY;
    assert!(!state.tick(now, playing));
    go.send(()).unwrap();
    while state.busy() {
        std::thread::sleep(Duration::from_millis(5));
        state.poll(now);
    }
    assert!(
        state.take_saved(),
        "the set finished before the game is kept"
    );
    assert_eq!(state.totals.verified, 2);
    assert!(!state.tick(now + AFTER_OTHER_WORK, playing));
    assert!(state.status_line().contains("retroarch"));
    state.gaming = None;
    assert!(
        state.tick(now + AFTER_OTHER_WORK, ready()),
        "no click needed"
    );
}

/// Owner, 2027-01-02: "Activity reports accurately distinguish" what was
/// examined and what was not. A run that could not go on gives its own
/// reason, never "other library work", and games without an answer are
/// counted with theirs.
#[test]
fn a_run_that_could_not_go_on_says_why_and_counts_the_games_without_an_answer() {
    use archivefs_core::dat::reaudit::{ReauditNote, ReauditReport};
    let mut state = State::default();
    let now = Instant::now();
    state.tick(now, ready());
    let notes = (0..6)
        .map(|id| ReauditNote {
            archive_id: id,
            source_id: "set".into(),
            path: format!("/home/user/games/{id}").into(),
            reason: archivefs_core::dat::library_verification::GAME_IS_A_FOLDER.into(),
        })
        .collect();
    state.start_with(move |_, _, _| {
        Ok(AutoPassReport {
            first_match: Some(ReauditReport {
                not_checked: notes,
                ..Default::default()
            }),
            held: Some(AutoPassHeld::Failed(
                "the drive your library is on is full".into(),
            )),
            ..Default::default()
        })
    });
    while state.busy() {
        std::thread::sleep(Duration::from_millis(5));
        state.poll(now);
    }
    let line = state.status_line();
    assert!(
        line.contains("because the drive your library is on is full"),
        "{line}"
    );
    state.problem = None;
    state.up_to_date = true;
    let line = state.status_line();
    assert!(
        line.contains("6 could not be compared (This game is a folder"),
        "{line}"
    );
}
