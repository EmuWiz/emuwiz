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
