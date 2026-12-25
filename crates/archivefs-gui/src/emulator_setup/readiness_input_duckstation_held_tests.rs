//! What DuckStation Play starts reaches the window only as a held answer: a
//! program on a drive that does not answer is looked at once, on a thread of
//! its own, and the window never waits for it.
use super::*;
use crate::emulator_setup::chosen_copy::Wait;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

fn stores() -> &'static program_facts::Stores {
    Box::leak(Box::new(program_facts::Stores::new()))
}

fn inputs() -> DuckStationResolutionInputs {
    DuckStationResolutionInputs::from_environment(
        &crate::emulator_setup_overrides::EmulatorPathOverrides::default(),
        &[],
    )
    .expect("a home folder")
}

/// The card is drawn 100 times while the drive that holds the program does
/// not answer: one look is started, and each draw is handed "checking" at once.
#[test]
fn a_program_on_a_silent_drive_is_looked_at_once_and_the_window_never_waits() {
    HOLD_DUCKSTATION.set(true);
    let stores = stores();
    let looks = Arc::new(AtomicUsize::new(0));
    let started = Instant::now();
    for _ in 0..100 {
        let looked = Arc::clone(&looks);
        let answer = held_duckstation_selection_with(stores, inputs(), move |_| {
            looked.fetch_add(1, Ordering::SeqCst);
            loop {
                std::thread::park();
            }
        });
        assert!(
            matches!(answer, Err(Wait::Checking)),
            "the window is told it is being checked, not that the program is gone"
        );
    }
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "100 draws took {:?}",
        started.elapsed()
    );
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        looks.load(Ordering::SeqCst),
        1,
        "one look, not one per draw"
    );
    HOLD_DUCKSTATION.set(false);
}

/// Once the look has answered, the answer is handed over and stands.
#[test]
fn an_answered_look_is_handed_over_and_stands() {
    HOLD_DUCKSTATION.set(true);
    let stores = stores();
    let looks = Arc::new(AtomicUsize::new(0));
    let until = Instant::now() + Duration::from_secs(20);
    let answer = loop {
        let looked = Arc::clone(&looks);
        match held_duckstation_selection_with(stores, inputs(), move |inputs| {
            looked.fetch_add(1, Ordering::SeqCst);
            select_for_launch(&inputs)
        }) {
            Err(Wait::Checking) => {
                assert!(Instant::now() < until, "never answered");
                std::thread::sleep(Duration::from_millis(10));
            }
            other => break other,
        }
    };
    assert!(answer.is_ok(), "{:?}", answer.err());
    let again =
        held_duckstation_selection_with(stores, inputs(), |inputs| select_for_launch(&inputs));
    assert!(again.is_ok());
    assert_eq!(looks.load(Ordering::SeqCst), 1);
    HOLD_DUCKSTATION.set(false);
}

/// A drive that does not answer is said to be silent, in words of its own:
/// never "gone", never "can't be found".
#[test]
fn a_drive_that_does_not_answer_is_not_said_to_be_gone() {
    let waiting = vec![("DuckStation".to_owned(), Wait::NotAnswering)];
    for chosen in [None, Some("/drive/DuckStation.AppImage".to_owned())] {
        let found =
            crate::emulator_setup::chosen_copy::still_checking(&[], &waiting, |_| chosen.clone());
        assert_eq!(found.len(), 1, "{chosen:?}");
        let said = &found[0].sentence;
        assert!(said.contains("not answering"), "{said}");
        assert!(
            !said.contains("gone") && !said.contains("can't be found"),
            "{said}"
        );
        assert!(
            said.contains("Nothing starts by itself"),
            "nothing starts meanwhile: {said}"
        );
    }
    // And while it is only being checked, Play waits.
    let checking = vec![("DuckStation".to_owned(), Wait::Checking)];
    let found = crate::emulator_setup::chosen_copy::still_checking(&[], &checking, |_| None);
    assert!(
        found[0].sentence.contains("Play waits"),
        "{}",
        found[0].sentence
    );
}
