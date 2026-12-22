//! Cancel on a Play that waits for MAME's answer: nothing starts when the
//! answer arrives later.
use super::*;

#[test]
fn cancel_ends_a_play_that_waits_for_mame_and_a_late_answer_starts_nothing() {
    let context = egui::Context::default();
    let mut workflows = NativeWorkflows::new(context.clone());
    workflows.selected_game = Some(1);
    workflows.pending_play = Some((1, context.cumulative_pass_nr()));
    workflows.pending_on_card = true;
    workflows.waiting_for_arcade_check = true;
    workflows.rechecking_arcade = true;
    workflows.play_asked = Some((1, std::time::Instant::now()));
    assert!(workflows.play_waits_for_arcade_check());

    let route = workflows.readiness_action_route(&context, ReadinessAction::CancelCheck, 1);
    assert!(route.is_none());
    assert!(workflows.pending_play.is_none(), "Play is still queued");
    assert!(!workflows.pending_on_card);
    assert!(!workflows.play_waits_for_arcade_check());
    assert!(workflows.play_asked.is_none());
    // MAME answers a moment later: no queued Play is left to start the game.
    assert!(!pending_play_is_live(
        workflows.pending_play,
        1,
        context.cumulative_pass_nr()
    ));
    assert!(!workflows.launch_active());
}
