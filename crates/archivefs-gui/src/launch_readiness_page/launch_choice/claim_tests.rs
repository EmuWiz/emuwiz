//! One-time choices are used up only by a successful start of that game with
//! that program (owner rule, 2026-12-24), for every launch state.

use std::sync::mpsc;

use super::*;
use crate::launch_readiness_page::{
    AmigaWHDLoadLaunchState, AmigaWHDLoadStage, DolphinLaunchStage, DolphinLaunchState,
    Pcsx2LaunchStage, Pcsx2LaunchState, StandaloneLaunchStage, StandaloneLaunchState,
};
use archivefs_core::launch::launch_choice::LaunchOnceChoice;

fn claim(game: &str, option: &str) -> UseClaim {
    UseClaim {
        game_key: game.into(),
        option_id: option.into(),
    }
}

fn state_with_once(game: &str, option: &str) -> LaunchChoiceState {
    let mut state = LaunchChoiceState::default();
    state.once = Some(LaunchOnceChoice {
        platform_id: "P".into(),
        game_key: game.into(),
        option_id: option.into(),
    });
    state
}

/// A launch state whose phase the test scripts: stands for any route.
struct Scripted {
    slot: Option<UseClaim>,
    phase: StartPhase,
}

impl ClaimedStart for Scripted {
    const REPLACES_WHEN_BUSY: bool = false;
    fn claim_slot(&mut self) -> &mut Option<UseClaim> {
        &mut self.slot
    }
    fn start_phase(&self) -> StartPhase {
        self.phase
    }
    fn is_busy(&self) -> bool {
        self.phase == StartPhase::Starting
    }
}

#[test]
fn a_refused_start_keeps_the_choice() {
    let mut choices = state_with_once("A", "standalone/x/1");
    let mut route = Scripted {
        slot: None,
        phase: StartPhase::Starting,
    };
    route.begin_claim(false, Some(claim("A", "standalone/x/1")));
    assert!(route.take_success().is_none(), "still starting");
    route.phase = StartPhase::Failed;
    assert!(route.take_success().is_none());
    assert!(route.slot.is_none(), "a failed start drops only its claim");
    assert!(choices.once.is_some());
    choices.used_by_success(&claim("A", "standalone/x/2"));
    assert!(choices.once.is_some(), "another program's success");
}

#[test]
fn another_game_keeps_the_choice_and_the_own_success_uses_it_up() {
    let mut choices = state_with_once("A", "standalone/x/1");
    choices.used_by_success(&claim("B", "standalone/x/1"));
    assert!(choices.once.is_some(), "another game's success");
    let mut route = Scripted {
        slot: None,
        phase: StartPhase::Starting,
    };
    route.begin_claim(false, Some(claim("A", "standalone/x/1")));
    route.phase = StartPhase::Started;
    let won = route.take_success().expect("the start succeeded");
    choices.used_by_success(&won);
    assert!(choices.once.is_none(), "its own success uses it up");
    assert!(route.take_success().is_none(), "handed over once");
}

#[test]
fn a_program_that_started_and_closed_at_once_still_counts() {
    // The phase after a start is Started whether the program still runs or
    // has already ended: a closed program is not a refused start.
    let mut route = Scripted {
        slot: None,
        phase: StartPhase::Starting,
    };
    route.begin_claim(false, Some(claim("A", "o")));
    route.phase = StartPhase::Started;
    assert!(route.take_success().is_some());
}

#[test]
fn a_second_press_while_starting_neither_replaces_nor_uses_up_a_new_choice() {
    // A is starting with choice 1; the player makes choice 2 (same game) and
    // presses again: the guarded route ignores the press, the claim stays
    // the first start's, and its success does not eat choice 2.
    let mut choices = state_with_once("A", "standalone/x/1");
    let mut route = Scripted {
        slot: None,
        phase: StartPhase::Starting,
    };
    route.begin_claim(false, Some(claim("A", "standalone/x/1")));
    choices.once = Some(LaunchOnceChoice {
        platform_id: "P".into(),
        game_key: "A".into(),
        option_id: "standalone/x/2".into(),
    });
    route.begin_claim(true, Some(claim("A", "standalone/x/2")));
    assert_eq!(route.slot, Some(claim("A", "standalone/x/1")));
    route.phase = StartPhase::Started;
    choices.used_by_success(&route.take_success().unwrap());
    assert!(
        choices.once.is_some(),
        "the first start's success must not eat choice 2"
    );
}

#[test]
fn a_start_without_a_claim_never_uses_the_choice_up() {
    let mut choices = state_with_once("A", "standalone/x/1");
    let mut route = Scripted {
        slot: None,
        phase: StartPhase::Starting,
    };
    route.begin_claim(false, None);
    route.phase = StartPhase::Started;
    assert!(route.take_success().is_none());
    assert!(choices.once.is_some());
    let _ = &mut choices;
}

/// The real states: a start whose worker ends without an answer is a failed
/// start (only its claim goes), a start in preparation is not yet a success,
/// for every launch state.
#[test]
fn the_real_states_report_starting_and_a_vanished_worker_as_failed() {
    let one = Some(claim("A", "o"));
    macro_rules! check {
        ($state:expr, $stage:expr, $tuple:expr) => {{
            let (sender, receiver) = mpsc::channel();
            let mut state = $state;
            state.tracked = Some($tuple($stage(receiver)));
            state.claim = one.clone();
            assert_eq!(state.start_phase(), StartPhase::Starting);
            assert!(ClaimedStart::take_success(&mut state).is_none());
            assert_eq!(state.claim, one, "kept while starting");
            drop(sender);
            state.poll();
            assert_eq!(state.start_phase(), StartPhase::Failed);
            assert!(ClaimedStart::take_success(&mut state).is_none());
            assert!(state.claim.is_none(), "a vanished worker drops its claim");
        }};
    }
    check!(
        StandaloneLaunchState::default(),
        StandaloneLaunchStage::Starting,
        |stage| (std::path::PathBuf::from("g"), "x".to_owned(), stage)
    );
    check!(
        AmigaWHDLoadLaunchState::default(),
        AmigaWHDLoadStage::Starting,
        |stage| (std::path::PathBuf::from("g"), "x".to_owned(), stage)
    );
    check!(
        DolphinLaunchState::default(),
        |receiver| DolphinLaunchStage::Starting { receiver },
        |stage| (
            crate::launch_readiness_page::DolphinLaunchKey {
                content_path: "g".into(),
                profile_id: "p".into(),
            },
            stage
        )
    );
    check!(
        Pcsx2LaunchState::default(),
        |receiver| Pcsx2LaunchStage::Starting { receiver },
        |stage| (
            crate::launch_readiness_page::Pcsx2LaunchKey {
                content_path: "g".into(),
                profile_id: "p".into(),
            },
            stage
        )
    );
}
