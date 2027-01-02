use super::*;
use archivefs_core::dat::reaudit::ReauditReport;

fn ready() -> Frame {
    Frame {
        ready: true,
        ..Default::default()
    }
}

fn set(system: &str, verified: usize, no_match: usize) -> [AutoPassProgress; 2] {
    [
        AutoPassProgress::Run(ReauditProgress::SetStarted {
            source_id: "a-list".into(),
            platform: system.into(),
            games: verified + no_match,
            done: 0,
            planned: verified + no_match,
        }),
        AutoPassProgress::Run(ReauditProgress::SetSaved {
            verified,
            no_match,
            ambiguous: 0,
            not_checked: 0,
        }),
    ]
}

/// One pass as the application runs it.
fn run(
    state: &mut State,
    now: Instant,
    left: &[(&str, usize)],
    sets: Vec<AutoPassProgress>,
    more: bool,
) {
    let left = left.iter().map(|(s, n)| ((*s).to_string(), *n)).collect();
    assert_eq!(state.begin_system(), None);
    state.start_with(move |_, _, progress| {
        progress(AutoPassProgress::Planned { left });
        for step in sets {
            progress(step);
        }
        Ok(AutoPassReport {
            first_match: Some(ReauditReport::default()),
            left_for_later: usize::from(more),
            plan_kept: more,
            ..Default::default()
        })
    });
    wait(state, now);
}

fn wait(state: &mut State, now: Instant) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while state.busy() {
        assert!(Instant::now() < deadline, "the pass never finished");
        std::thread::sleep(Duration::from_millis(5));
        state.poll(now);
    }
}

fn off() -> State {
    State {
        enabled: false,
        ..Default::default()
    }
}

/// One press reads everything, network storage too, in as many passes as it
/// takes, with the automatic setting off, and ends by itself.
#[test]
fn one_press_runs_to_the_end_over_every_system_and_changes_no_setting() {
    let mut state = off();
    let now = Instant::now();
    assert!(!state.tick(now, ready()), "nothing by itself");
    state.check_whole_library(now, true);
    assert!(state.take_whole_changed(), "kept for the next start");
    assert!(state.reads_remote());
    assert!(state.tick(now, ready()));
    run(
        &mut state,
        now,
        &[("GBA", 3), ("PSX", 2)],
        set("GBA", 1, 1).into(),
        true,
    );
    let words = state.whole_library_words().unwrap();
    assert!(
        words.starts_with("2 of 5 games: 1 verified, 1 in no installed catalogue"),
        "{words}"
    );
    let later = now + NEXT_PASS + Duration::from_secs(1);
    assert!(state.tick(later, ready()), "the next pass follows");
    let sets = [set("GBA", 1, 0), set("PSX", 2, 0)].concat();
    run(&mut state, later, &[("GBA", 1), ("PSX", 2)], sets, false);
    assert!(state.whole.is_none());
    assert!(state.take_whole_changed());
    let result = state.whole_result.clone().unwrap();
    assert!(
        result.starts_with(
            "Done. Checked 5 games: 4 verified, 1 in no installed catalogue, 0 need a choice."
        ),
        "{result}"
    );
    assert!(!state.enabled && !state.include_remote && !state.reads_remote());
    assert!(!state.tick(later + Duration::from_secs(3600), ready()));
}

/// A pass that began before the press leaves network storage out: its end is
/// not the end of the whole library, and its games are not counted in.
#[test]
fn a_pass_from_before_the_press_does_not_end_it() {
    let mut state = State::default();
    let now = Instant::now();
    state.begin_system();
    let (go, wait_for) = std::sync::mpsc::channel::<()>();
    state.start_with(move |cancel, _, _| {
        wait_for.recv().unwrap();
        assert!(cancel.load(Ordering::Relaxed), "it gives way to the press");
        Ok(AutoPassReport::default())
    });
    state.check_whole_library(now, true);
    go.send(()).unwrap();
    wait(&mut state, now);
    assert!(state.whole.is_some());
    assert!(state.whole_result.is_none());
    assert!(state.tick(now + Duration::from_secs(3600), ready()));
}

#[test]
fn it_waits_for_a_game_is_paused_and_goes_on_after_a_restart() {
    let mut state = off();
    let now = Instant::now();
    state.check_whole_library(now, true);
    state.note_gaming(Some("a game".into()));
    let playing = Frame {
        gaming: true,
        ..ready()
    };
    assert!(!state.tick(now, playing));
    assert_eq!(state.held_by_game(), Some("a game"));
    assert!(state.whole_library_words().unwrap().contains("Paused"));
    state.note_gaming(None);
    assert!(state.tick(now, ready()));

    state.stop_for_session();
    assert!(!state.tick(now + Duration::from_secs(60), ready()));
    assert!(state.whole.is_some(), "a pause does not end it");
    state.resume(now);
    assert!(state.tick(now, ready()));

    // The next start: nothing is pressed, and the setting is still off.
    let mut next = off();
    next.go_on_with_whole_library(state.whole.is_some(), true);
    next.tick(now, ready());
    assert!(next.reads_remote());
    assert!(next.tick(now + FIRST_DELAY + Duration::from_secs(1), ready()));
}

#[test]
fn stop_ends_it_and_says_what_was_checked() {
    let mut state = off();
    let now = Instant::now();
    state.check_whole_library(now, true);
    run(
        &mut state,
        now,
        &[("GBA", 9)],
        set("GBA", 2, 1).into(),
        true,
    );
    state.stop_whole_library();
    assert!(!state.tick(now + Duration::from_secs(3600), ready()));
    let words = state.whole_result.clone().unwrap();
    assert!(
        words.starts_with("Stopped. Checked 3 games: 2 verified"),
        "{words}"
    );
}

/// The person sees games and size before the press, network storage apart.
#[test]
fn games_and_size_are_said_before_the_press_with_network_storage_apart() {
    let left = ToIdentify {
        first: 5,
        again: 3,
        network: 2,
        no_catalogue: 4,
        away: 1,
        local_bytes: 3 << 30,
        network_bytes: 40 << 30,
    };
    assert_eq!((left.games(true), left.games(false)), (10, 8));
    let local = left.local_words();
    assert!(
        local.contains("5 never checked, 3 checked before, to be checked again")
            && local.contains(&size_words(3 << 30)),
        "{local}"
    );
    let network = left.network_words();
    assert!(
        network.contains("2 games on network storage") && network.contains(&size_words(40 << 30)),
        "{network}"
    );
    assert_eq!(
        left.left_out_words(),
        "Left out: 4 without a suitable catalogue, 1 on storage that cannot be reached now."
    );
}

/// Left out by the person, network storage is not read, also after a restart.
#[test]
fn network_storage_can_be_left_out() {
    let mut state = off();
    let now = Instant::now();
    state.check_whole_library(now, false);
    assert!(state.runs_by_itself() && !state.reads_remote());
    let mut next = off();
    next.go_on_with_whole_library(true, false);
    assert!(next.runs_by_itself() && !next.reads_remote());
}
