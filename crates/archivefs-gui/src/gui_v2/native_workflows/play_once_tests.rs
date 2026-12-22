//! "Play once using …" is a one-time choice held in memory: an ordinary
//! Play never inherits it, and the Launch page's own "Use once" is left
//! alone. Nothing here reads or writes saved choices.

use super::*;
use archivefs_core::launch::launch_choice::LaunchOnceChoice;
use launch_readiness_page::launch_choice::LaunchChoiceAction;

fn once() -> LaunchOnceChoice {
    LaunchOnceChoice {
        platform_id: "Dreamcast".into(),
        game_key: "fixture".into(),
        option_id: "retroarch/native/user/flycast".into(),
    }
}

#[test]
fn an_ordinary_play_drops_an_earlier_play_once() {
    let context = egui::Context::default();
    let mut workflows = NativeWorkflows::new(context.clone());
    workflows.app.state = LoadState::embedded_host();
    workflows
        .app
        .emulator_readiness
        .launch_choices
        .handle(LaunchChoiceAction::UseOnce(once()));
    workflows.play_once_for = Some(7);
    let _ = workflows.readiness_action_route(&context, ReadinessAction::Play, 7);
    assert_eq!(workflows.play_once_for, None);
    assert_eq!(workflows.app.emulator_readiness.launch_choices.once, None);

    // The Launch page's own "Use once" (not set by Play once) stays.
    workflows
        .app
        .emulator_readiness
        .launch_choices
        .handle(LaunchChoiceAction::UseOnce(once()));
    let _ = workflows.readiness_action_route(&context, ReadinessAction::Play, 7);
    assert_eq!(
        workflows.app.emulator_readiness.launch_choices.once,
        Some(once())
    );
}
