//! What the PS2 card showed about the BIOS when Play was pressed stays what the
//! press goes by, even when the card is redrawn with a different answer.

use super::*;
use archivefs_core::launch::Pcsx2ExpectedFirmware as Expected;

fn pressed_on(card: launch_readiness_page::LaunchReadinessInput) -> NativeWorkflows {
    let mut workflows = NativeWorkflows::new(egui::Context::default());
    workflows.selected_game = Some(7);
    workflows.offer_play_for_test = Some(7);
    workflows.launch_input_memo.set_for_test(card);
    workflows
}

#[test]
fn a_verified_card_stays_verified_for_the_press_after_the_card_changes_to_chooses() {
    let (verified, chooses, _folder) =
        launch_readiness_page::tests::verified_and_choosing_inputs("c2-route");
    // The card is what the memo drew; Play is pressed on it.
    let mut workflows = pressed_on(verified);
    let context = egui::Context::default();
    let _ = workflows.readiness_action_route(&context, ReadinessAction::Play, 7);
    assert_eq!(workflows.play_shown_firmware, Some((7, Expected::Verified)));
    // The BIOS goes: the card is redrawn as "PCSX2 chooses". The press keeps
    // what it was pressed on.
    workflows.launch_input_memo.set_for_test(chooses.clone());
    assert_eq!(workflows.play_shown_firmware, Some((7, Expected::Verified)));
    // A request built from the new card is turned back to Verified, so the
    // core refuses it for the BIOS instead of starting silently.
    let launch_readiness_page::GamerPlayAction::Launch(mut request) =
        launch_readiness_page::gamer_play_action(&chooses)
    else {
        panic!("the chooses card offers Play");
    };
    launch_readiness_page::keep_shown_firmware(&mut request, Some(Expected::Verified));
    let launch_readiness_page::TypedLaunchRequest::Pcsx2(request, _) = &*request else {
        panic!("not a PCSX2 request");
    };
    assert_eq!(request.expected_firmware, Expected::Verified);
}

#[test]
fn play_once_takes_the_card_state_for_its_route_too() {
    let (verified, _, _folder) =
        launch_readiness_page::tests::verified_and_choosing_inputs("c2-once");
    let mut workflows = pressed_on(verified);
    assert_eq!(workflows.play_shown_firmware, None);
    // Through the route a button press takes: if the "Play once using ..."
    // route forgot to take the card's state, this would stay `None`.
    let context = egui::Context::default();
    let _ = workflows.readiness_action_route(&context, ReadinessAction::PlayOnceInstead, 7);
    assert_eq!(workflows.play_shown_firmware, Some((7, Expected::Verified)));
}
