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

/// Every place that starts a launch, and how each one handles the one-time
/// choice. A new start route that is not listed here fails this test, so it
/// cannot be added without saying how its start ends the choice (the claim
/// travels with the start and is ended in one place, the application's
/// frame: `app_polling::poll_and_reconcile`, which also takes what a page's
/// own state reports with `launch_choice::report_success`). A start that
/// carries no claim (a route without a plan, or a Play that cannot be traced
/// to one candidate) never uses a one-time choice up: it stands. That is the
/// rule, not an accident.
#[test]
fn every_start_route_is_listed_with_how_it_ends_the_one_time_choice() {
    // (file, text of the call, how many, claim handling that must be there)
    const ROUTES: &[(&str, &str, usize, &str)] = &[
        // Gamer View Play: the claim of its own plan.
        ("app_pages.rs", "request.start(", 1, "use_claim("),
        // Library card / Game Details / Big Picture Play, from its own plan.
        (
            "gui_v2/native_workflows.rs",
            "request.start(",
            1,
            "use_claim(",
        ),
        // RetroArch and PCSX2 starts with cheats: offered, adopted at start.
        (
            "gui_v2/native_workflows.rs",
            ".start_library_cheats(",
            2,
            "offer_claim(",
        ),
        // A disc from its ZIP: no claim offered; xemu names its own game and
        // program when it has started, which is what ends the choice.
        (
            "gui_v2/native_workflows.rs",
            ".start_disc_zip(",
            1,
            "start_disc_zip(",
        ),
        // The Launch page's own buttons: the claim of the card.
        (
            "launch_readiness_page.rs",
            "start_with_claim(",
            3,
            "offer_claim(card_claim",
        ),
        // The MAME Playing Library: the machine with that MAME, reported to
        // the application's frame.
        (
            "gui_v2/mame_reconstruction/playing.rs",
            ".start_mame_revalidated",
            2,
            "report_success(",
        ),
    ];
    fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    walk(&src, &mut files);
    let patterns = [
        "request.start(",
        ".start_library_cheats(",
        ".start_disc_zip(",
        "start_with_claim(",
        ".start_mame_revalidated",
    ];
    for path in files {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let relative = path
            .strip_prefix(&src)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        if name == "tests.rs" || name.ends_with("_tests.rs") || relative.contains("tests/") {
            continue;
        }
        let mut text = std::fs::read_to_string(&path).unwrap();
        if let Some(at) = text.find("#[cfg(test)]\nmod tests") {
            text.truncate(at);
        }
        for pattern in patterns {
            let found = text.matches(pattern).count();
            let listed = ROUTES
                .iter()
                .find(|(file, call, _, _)| *file == relative && *call == pattern);
            match listed {
                Some((_, _, count, handling)) => {
                    assert_eq!(
                        found, *count,
                        "{relative}: {pattern} appears {found} times, listed {count}: say how the new start handles the one-time choice"
                    );
                    assert!(
                        text.contains(handling),
                        "{relative}: the {pattern} route must use {handling}"
                    );
                }
                None => assert_eq!(
                    found, 0,
                    "{relative}: {pattern} is a start route that is not listed; say how it ends the one-time choice"
                ),
            }
        }
    }
}
