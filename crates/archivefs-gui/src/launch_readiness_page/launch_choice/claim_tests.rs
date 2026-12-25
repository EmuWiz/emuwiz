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
    LaunchChoiceState {
        once: Some(LaunchOnceChoice {
            platform_id: "P".into(),
            game_key: game.into(),
            option_id: option.into(),
        }),
        ..LaunchChoiceState::default()
    }
}

/// A launch state whose phase the test scripts: stands for any route. Its
/// "start" adopts what was offered, exactly as the real states do.
struct Scripted {
    slot: Option<UseClaim>,
    offer: Option<UseClaim>,
    phase: StartPhase,
}

impl Scripted {
    fn new() -> Self {
        Self {
            slot: None,
            offer: None,
            phase: StartPhase::Idle,
        }
    }

    /// A button press: the claim is offered, the start adopts it.
    fn press(&mut self, claim: Option<UseClaim>) {
        self.offer_claim(claim);
        self.adopt_offer();
        self.offer_claim(None);
        self.phase = StartPhase::Starting;
    }
}

impl ClaimedStart for Scripted {
    fn claim_slot(&mut self) -> &mut Option<UseClaim> {
        &mut self.slot
    }
    fn offer_slot(&mut self) -> &mut Option<UseClaim> {
        &mut self.offer
    }
    fn start_phase(&self) -> StartPhase {
        self.phase
    }
}

#[test]
fn a_refused_start_keeps_the_choice() {
    let mut choices = state_with_once("A", "standalone/x/1");
    let mut route = Scripted::new();
    route.press(Some(claim("A", "standalone/x/1")));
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
    let mut route = Scripted::new();
    route.press(Some(claim("A", "standalone/x/1")));
    route.phase = StartPhase::Started;
    let won = route.take_success().expect("the start succeeded");
    choices.used_by_success(&won);
    assert!(choices.once.is_none(), "its own success uses it up");
    assert!(route.take_success().is_none(), "handed over once");
}

#[test]
fn a_program_that_started_and_closed_at_once_still_counts() {
    let mut route = Scripted::new();
    route.press(Some(claim("A", "o")));
    route.phase = StartPhase::Started;
    assert!(route.take_success().is_some());
}

#[test]
fn a_new_choice_is_never_eaten_by_the_success_of_an_earlier_start() {
    // A starts with choice 1; the player then makes choice 2 (same game, other
    // program); A's success compares game AND option id with choice 2.
    let mut choices = state_with_once("A", "standalone/x/1");
    let mut route = Scripted::new();
    route.press(Some(claim("A", "standalone/x/1")));
    choices.once = Some(LaunchOnceChoice {
        platform_id: "P".into(),
        game_key: "A".into(),
        option_id: "standalone/x/2".into(),
    });
    route.phase = StartPhase::Started;
    choices.used_by_success(&route.take_success().unwrap());
    assert!(
        choices.once.is_some(),
        "choice 2 is not the one that start used"
    );
}

#[test]
fn a_start_without_a_claim_clears_the_claim_of_the_start_before() {
    let mut route = Scripted::new();
    route.press(Some(claim("A", "o")));
    // A direct start (a button with nothing on offer) replaces the first.
    route.press(None);
    route.phase = StartPhase::Started;
    assert!(
        route.take_success().is_none(),
        "the second start must not be credited with the first's claim"
    );
}

/// The real states: a start whose worker ends without an answer is a failed
/// start (only its claim goes), a start in preparation is not yet a success,
/// for every launch state.
// The states hold private fields; the script sets them directly.
#[allow(clippy::field_reassign_with_default)]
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

/// What a person sees when a PCSX2 start runs up beside a RetroArch that is
/// already running: the PCSX2 start uses the one-time choice up, and the
/// RetroArch that was running before does not (both states at once, as the
/// frame sees them).
#[test]
fn a_start_beside_a_running_one_uses_the_choice_up_alone() {
    let mut choices = state_with_once("A", "standalone/pcsx2/x");
    // RetroArch started earlier without this choice and is still running.
    let mut retroarch = Scripted::new();
    retroarch.press(None);
    retroarch.phase = StartPhase::Started;
    // PCSX2 is started with the choice's claim.
    let mut pcsx2 = Scripted::new();
    pcsx2.press(Some(claim("A", "standalone/pcsx2/x")));
    pcsx2.phase = StartPhase::Starting;
    // Frame 1: the PCSX2 start is still preparing: nothing is used up.
    for success in [retroarch.take_success(), pcsx2.take_success()]
        .into_iter()
        .flatten()
    {
        choices.used_by_success(&success);
    }
    assert!(
        choices.once.is_some(),
        "still preparing, RetroArch has none"
    );
    // Frame 2: PCSX2 has started while RetroArch still runs.
    pcsx2.phase = StartPhase::Started;
    for success in [retroarch.take_success(), pcsx2.take_success()]
        .into_iter()
        .flatten()
    {
        choices.used_by_success(&success);
    }
    assert!(choices.once.is_none(), "the PCSX2 start used it up");
}
