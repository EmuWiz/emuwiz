use super::*;
use archivefs_core::dat::reaudit::ReauditReport;

fn ready() -> Frame {
    Frame {
        ready: true,
        ..Default::default()
    }
}

fn report(read: usize, verified: usize, held: Option<AutoPassHeld>) -> AutoPassReport {
    AutoPassReport {
        recheck: Some(ReauditReport {
            planned: read,
            verified,
            no_match: read - verified,
            saved: read,
            ..Default::default()
        }),
        held,
        ..Default::default()
    }
}

/// The worker of one pass, as the application starts it.
fn run(state: &mut State, now: Instant, result: Result<AutoPassReport, String>) -> Option<String> {
    let system = state.begin_system();
    state.start_with(move |_, _, _| result);
    let deadline = Instant::now() + Duration::from_secs(10);
    while state.busy() {
        assert!(Instant::now() < deadline, "the pass never finished");
        std::thread::sleep(Duration::from_millis(5));
        state.poll(now);
    }
    system
}

fn ended(state: &State, system: &str) -> String {
    match state.system_check(system) {
        Some(SystemCheck::Ended(words)) => words,
        other => panic!("not ended: {other:?}"),
    }
}

fn switched_off() -> State {
    State {
        enabled: false,
        ..Default::default()
    }
}

#[test]
fn a_system_is_checked_with_automatic_identification_off_which_stays_off() {
    let mut state = switched_off();
    let now = Instant::now();
    assert!(!state.tick(now, ready()), "nothing by itself");
    state.check_system("SNES");
    assert!(state.tick(now, ready()), "the press starts it at once");
    let system = run(&mut state, now, Ok(report(4, 3, None)));
    assert_eq!(system.as_deref(), Some("SNES"));
    assert_eq!(
        ended(&state, "SNES"),
        "Checked 4 games: 3 verified, 1 in no installed catalogue, 0 need a choice."
    );
    assert_eq!(state.system_check("NES"), None, "only on its own page");
    assert!(!state.enabled);
    assert!(
        !state.tick(now + Duration::from_secs(3600), ready()),
        "no automatic pass follows"
    );
}

#[test]
fn a_check_gives_way_to_a_game_and_to_other_work_and_goes_on_by_itself() {
    let mut state = switched_off();
    let now = Instant::now();
    state.note_gaming(Some("a game".into()));
    state.check_system("SNES");
    let playing = Frame {
        gaming: true,
        ..ready()
    };
    assert!(!state.tick(now, playing));
    assert!(matches!(
        state.system_check("SNES"),
        Some(SystemCheck::Waiting(why)) if why.starts_with("Waiting ")
    ));
    assert_eq!(state.held_by_game(), Some("a game"));
    state.note_gaming(None);
    assert!(state.tick(now, ready()));
    // Other work came in the middle: two games are done, the rest goes on.
    run(&mut state, now, Ok(report(2, 2, Some(AutoPassHeld::Busy))));
    assert!(matches!(
        state.system_check("SNES"),
        Some(SystemCheck::Waiting(_))
    ));
    assert!(!state.tick(now, ready()), "not in the same moment");
    let later = now + AFTER_OTHER_WORK;
    assert!(state.tick(later, ready()));
    run(&mut state, later, Ok(report(3, 1, None)));
    assert!(ended(&state, "SNES").starts_with("Checked 5 games: 3 verified, 2 in no"));
}

#[test]
fn the_automatic_pass_gives_way_to_the_person_and_follows_afterwards() {
    let mut state = State::default();
    let now = Instant::now();
    let stop = state.person_stop_for_pass();
    state.begin_system();
    let (go, wait) = mpsc::channel::<()>();
    state.start_with(move |cancel, _, _| {
        let _ = wait.recv();
        assert!(cancel.load(Ordering::Relaxed));
        Ok(report(0, 0, Some(AutoPassHeld::Cancelled)))
    });
    state.tick(now, ready());
    assert!(
        !stop.load(Ordering::Relaxed),
        "not disturbed without a press"
    );
    state.check_system("SNES");
    state.tick(now, ready());
    assert!(stop.load(Ordering::Relaxed), "also while it gets ready");
    go.send(()).unwrap();
    while state.busy() {
        std::thread::sleep(Duration::from_millis(5));
        state.poll(now);
    }
    assert!(state.tick(now, ready()));
    assert_eq!(
        run(&mut state, now, Ok(report(1, 1, None))).as_deref(),
        Some("SNES")
    );
    assert!(state.due.is_some(), "the automatic pass goes on");
    assert_eq!(state.begin_system(), None);
}

#[test]
fn stop_ends_only_the_check_and_says_what_was_kept() {
    let mut state = switched_off();
    let now = Instant::now();
    state.check_system("SNES");
    state.stop_system_check();
    assert_eq!(ended(&state, "SNES"), "Stopped. Nothing was checked.");
    state.check_system("SNES");
    state.begin_system();
    state.start_with(|cancel, _, _| {
        while !cancel.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(report(1, 1, Some(AutoPassHeld::Cancelled)))
    });
    state.stop_system_check();
    while state.busy() {
        std::thread::sleep(Duration::from_millis(5));
        state.poll(now);
    }
    assert!(ended(&state, "SNES").starts_with("Stopped. Checked 1 game: 1 verified"));
    assert!(!state.stopped_for_session, "the automatic one is as it was");
    assert!(!state.tick(now + Duration::from_secs(60), ready()));
}

#[test]
fn a_check_that_cannot_run_says_why_and_is_not_tried_again_by_itself() {
    let mut state = switched_off();
    let now = Instant::now();
    state.check_system("SNES");
    run(
        &mut state,
        now,
        Ok(report(0, 0, Some(AutoPassHeld::Backup("no room".into())))),
    );
    assert!(ended(&state, "SNES").contains("library backup is needed"));
    assert!(!state.tick(now + Duration::from_secs(3600), ready()));
}

/// One count from start to end; `false` when none is wanted.
fn count_now(state: &mut State) -> bool {
    if !state.counts_wanted(ready()) {
        return false;
    }
    state.start_counts(|_| Ok(CollectionCounts::default()));
    let deadline = Instant::now() + Duration::from_secs(10);
    while state.counts_receiver.is_some() {
        assert!(Instant::now() < deadline, "the count never finished");
        std::thread::sleep(Duration::from_millis(5));
        state.poll_counts();
    }
    true
}

/// A worker that saved a game and then failed.
fn run_saved_then(state: &mut State, now: Instant, panics: bool) {
    state.start_with(move |_, _, progress| {
        progress(AutoPassProgress::GamesSaved(Some(vec![1])));
        if panics {
            std::panic::resume_unwind(Box::new("the worker ended"));
        }
        Err("the list could not be read".into())
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    while state.busy() {
        assert!(Instant::now() < deadline, "the pass never finished");
        std::thread::sleep(Duration::from_millis(5));
        state.poll(now);
    }
}

#[test]
fn the_first_count_gives_way_while_the_check_runs_and_is_made_afterwards() {
    let mut state = switched_off();
    let now = Instant::now();
    state.start_counts(|stop| {
        while !stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(2));
        }
        Err("given up".into())
    });
    let given_up = |state: &State| {
        let cancel = state.counts_cancel.as_ref().unwrap();
        cancel.load(Ordering::Relaxed)
    };
    state.check_system("SNES");
    state.count_gives_way(false);
    assert!(!given_up(&state), "not for a check that still waits");
    assert!(state.tick(now, ready()));
    state.begin_system();
    state.count_gives_way(false);
    assert!(given_up(&state));
    while state.counts_receiver.is_some() {
        std::thread::sleep(Duration::from_millis(5));
        state.poll_counts();
    }
    assert!(state.counts.is_none());
    assert!(
        !state.counts_wanted(ready()),
        "not started and given up over and over"
    );
    run(&mut state, now, Ok(report(1, 1, None)));
    assert!(count_now(&mut state), "made once the check has ended");
}

#[test]
fn paused_for_the_session_the_numbers_follow_a_check_once() {
    let mut state = State::default();
    let now = Instant::now();
    assert!(count_now(&mut state));
    state.stop_for_session();
    state.make_stale();
    assert!(!count_now(&mut state), "paused: nothing is read");
    state.check_system("SNES");
    assert!(!state.counts_wanted(ready()), "not before the check");
    run(&mut state, now, Ok(report(2, 2, None)));
    assert!(state.counting_again() && !state.pausing());
    assert!(count_now(&mut state), "without Resume");
    assert!(state.stopped_for_session, "still paused");
    state.make_stale();
    assert!(!count_now(&mut state), "that one count only");
    // Paused again in the middle of a check: nothing is read any more.
    state.check_system("SNES");
    state.stop_for_session();
    assert!(!count_now(&mut state));
}

#[test]
fn games_saved_before_an_error_are_counted_and_not_denied() {
    for panics in [false, true] {
        for system in [true, false] {
            let mut state = State::default();
            let now = Instant::now();
            assert!(count_now(&mut state));
            if system {
                state.check_system("SNES");
                state.begin_system();
            }
            run_saved_then(&mut state, now, panics);
            assert!(
                state.counts_stale,
                "panics {panics}, one system {system}: the old numbers stay"
            );
            if system {
                let words = ended(&state, "SNES");
                assert!(words.contains("keep their result"), "{words}");
            }
        }
    }
}

#[test]
fn a_check_cut_short_says_what_was_checked_and_why_it_stopped() {
    let mut state = switched_off();
    let now = Instant::now();
    let gate = || {
        Some(AutoPassHeld::Gate(
            "cannot inspect running process 1".into(),
        ))
    };
    state.check_system("SNES");
    run(&mut state, now, Ok(report(0, 0, gate())));
    let words = ended(&state, "SNES");
    assert!(words.starts_with("Nothing was checked: "), "{words}");
    state.check_system("SNES");
    run(&mut state, now, Ok(report(2, 1, gate())));
    let words = ended(&state, "SNES");
    assert!(
        words.starts_with("Checked 2 games: 1 verified") && words.contains("Then it stopped: "),
        "{words}"
    );
    assert!(!words.contains("Nothing was"), "{words}");
}

fn cut_off_state(enabled: bool) -> State {
    State {
        enabled,
        cut_off: || Some("ZX Spectrum".into()),
        ..Default::default()
    }
}

/// Owner, 2027-01-02: "Resume outstanding work automatically when background
/// identification is enabled." The system that was being checked when EmuWiz
/// closed comes first, also while the whole library is still being counted.
#[test]
fn a_check_that_was_cut_off_goes_on_first_without_the_count() {
    let mut state = cut_off_state(true);
    let now = Instant::now();
    assert!(!state.tick(now, ready()), "not in the first seconds");
    assert!(
        state
            .status_line()
            .starts_with("Going on with ZX Spectrum in a moment"),
        "{}",
        state.status_line()
    );
    // The count has begun and plans the automatic pass.
    assert!(
        state
            .count_due(now, ready())
            .is_some_and(|plan| plan.is_some())
    );
    let (let_go, held) = mpsc::channel::<()>();
    state.start_counts(move |_| {
        let _ = held.recv();
        Err("not needed".into())
    });
    let later = now + FIRST_DELAY;
    assert!(state.waits_for_the_plan());
    let busy = Frame {
        others_busy: true,
        ..ready()
    };
    assert!(!state.tick(later, busy), "other work still comes first");
    let playing = Frame {
        gaming: true,
        ..ready()
    };
    assert!(!state.tick(later, playing), "and so does a game");
    assert!(state.tick(later, ready()));
    let system = run(&mut state, later, Ok(report(40, 30, None)));
    assert_eq!(system.as_deref(), Some("ZX Spectrum"));
    drop(let_go);
    // Tried once: then the automatic passes go on as always.
    assert!(!state.going_on && state.wanted.is_none());
}

/// A system that cannot be read now gives way after one try.
#[test]
fn a_cut_off_check_that_finds_nothing_to_read_is_not_first_again() {
    let mut state = cut_off_state(true);
    let now = Instant::now();
    state.tick(now, ready());
    let later = now + FIRST_DELAY;
    assert!(state.tick(later, ready()));
    run(&mut state, later, Ok(report(0, 0, None)));
    assert!(state.wanted.is_none() && !state.going_on);
    assert!(state.due.is_some(), "the automatic pass follows");
}

/// Other work interrupts it; that is not a try.
#[test]
fn a_cut_off_check_that_gave_way_goes_on_afterwards() {
    let mut state = cut_off_state(true);
    let now = Instant::now();
    state.tick(now, ready());
    let later = now + FIRST_DELAY;
    assert!(state.tick(later, ready()));
    run(
        &mut state,
        later,
        Ok(report(10, 10, Some(AutoPassHeld::Busy))),
    );
    assert!(state.going_on);
    assert!(state.tick(later + AFTER_OTHER_WORK, ready()));
}

#[test]
fn nothing_goes_on_by_itself_with_automatic_identification_off() {
    let mut state = cut_off_state(false);
    let now = Instant::now();
    assert!(!state.tick(now, ready()));
    assert!(!state.tick(now + Duration::from_secs(3600), ready()));
    assert!(state.wanted.is_none());
    // Switched off while it waits: it was not asked for in this session.
    let mut state = cut_off_state(true);
    state.tick(now, ready());
    assert!(state.going_on);
    state.set_enabled(false, now);
    assert!(!state.tick(now + Duration::from_secs(3600), ready()));
}

#[test]
fn pressing_identify_for_the_same_system_makes_it_the_persons_own() {
    let mut state = cut_off_state(true);
    let now = Instant::now();
    state.tick(now, ready());
    state.check_system("ZX Spectrum");
    assert!(!state.going_on);
    assert!(state.tick(now, ready()), "at once, as for any press");
}

thread_local! {
    /// The note beside the library, as these tests keep it.
    static NOTE: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// EmuWiz as it opens, with what the last session left.
fn opened() -> State {
    State {
        cut_off: || NOTE.with_borrow(|note| note.clone()),
        note_cut_off: |system| NOTE.set(system.map(str::to_owned)),
        ..Default::default()
    }
}

/// A game that brings EmuWiz down must not be gone back to at every start.
#[test]
fn a_check_that_saved_nothing_before_a_crash_is_not_first_a_second_time() {
    NOTE.set(Some("ZX Spectrum".into()));
    let now = Instant::now();
    let later = now + FIRST_DELAY;
    let mut state = opened();
    state.tick(now, ready());
    assert!(state.tick(later, ready()));
    assert_eq!(state.begin_system().as_deref(), Some("ZX Spectrum"));
    // It ends here, without a word: nothing was saved.
    drop(state);
    let mut state = opened();
    state.tick(now, ready());
    assert!(!state.going_on && state.wanted.is_none());
    assert!(state.tick(later, ready()), "the usual order");
    assert_eq!(state.begin_system(), None);
}

#[test]
fn a_check_that_gives_way_is_noted_again_and_one_that_ends_is_not() {
    NOTE.set(Some("ZX Spectrum".into()));
    let now = Instant::now();
    let later = now + FIRST_DELAY;
    let mut state = opened();
    state.tick(now, ready());
    assert!(state.tick(later, ready()));
    run(
        &mut state,
        later,
        Ok(report(10, 10, Some(AutoPassHeld::Busy))),
    );
    assert_eq!(NOTE.take().as_deref(), Some("ZX Spectrum"));
    NOTE.set(Some("ZX Spectrum".into()));
    let again = later + AFTER_OTHER_WORK;
    assert!(state.tick(again, ready()));
    run(&mut state, again, Ok(report(10, 10, None)));
    assert_eq!(NOTE.take(), None);
}

/// Going on with a large system takes hours: the first count of the library,
/// which the pages wait for, runs beside it. A check the person asks for
/// still comes before the count.
#[test]
fn the_count_goes_on_beside_a_check_that_was_cut_off() {
    let mut state = cut_off_state(true);
    let now = Instant::now();
    state.tick(now, ready());
    assert!(state.tick(now + FIRST_DELAY, ready()));
    state.begin_system();
    assert!(state.counts_wanted(ready()), "the first count");
    let (let_go, held) = mpsc::channel::<()>();
    state.start_counts(move |_| {
        let _ = held.recv();
        Err("not needed".into())
    });
    let given_up = |state: &State| {
        state
            .counts_cancel
            .as_ref()
            .is_some_and(|cancel| cancel.load(Ordering::Relaxed))
    };
    state.count_gives_way(false);
    assert!(!given_up(&state));
    state.check_system("ZX Spectrum");
    state.count_gives_way(false);
    assert!(given_up(&state), "now the person asked for it");
    drop(let_go);
}

#[test]
fn closing_while_a_check_gets_ready_notes_it() {
    NOTE.set(None);
    let now = Instant::now();
    let mut state = opened();
    state.tick(now, ready());
    state.closing_cuts_off();
    assert_eq!(NOTE.take(), None, "nothing was being checked");
    state.check_system("ZX Spectrum");
    assert!(state.tick(now, ready()));
    state.begin_system();
    state.closing_cuts_off();
    assert_eq!(NOTE.take().as_deref(), Some("ZX Spectrum"));
    // Stopped by the person: nothing to go on with.
    state.stop_system_check();
    state.closing_cuts_off();
    assert_eq!(NOTE.take(), None);
}
