//! Two different programs named for one emulator: nothing is chosen by
//! itself; pressing one of the two buttons keeps that program in both places.

use super::*;
use crate::emulator_setup_overrides::{OverridableEmulator, ProgramState};
use archivefs_core::emulator_install_choice::{Choice, get_in_force, set_in_memory_for_test};
use launch_readiness_summary::ProgramSide;

#[test]
fn pressing_one_of_two_programs_keeps_it_in_both_places_and_nothing_chooses_by_itself() {
    let context = egui::Context::default();
    let mut workflows = NativeWorkflows::new(context.clone());
    workflows.app.state = LoadState::embedded_host();
    let (hand, saved) = (
        PathBuf::from("/apps/mame-by-hand"),
        PathBuf::from("/apps/mame-chosen"),
    );
    let mame = OverridableEmulator::Mame;
    set_in_memory_for_test(
        "mame",
        Some(Choice::Path {
            path: saved.clone(),
        }),
    );
    workflows
        .app
        .emulator_readiness
        .emulator_setup_overrides
        .set_executable_in_memory(mame, Some(hand.clone()));
    let state = |workflows: &NativeWorkflows| {
        workflows
            .app
            .emulator_readiness
            .emulator_setup_overrides
            .program(mame)
    };
    // The real-file comparison runs in the background: wait for its answer.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while state(&workflows) == ProgramState::Checking && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(matches!(state(&workflows), ProgramState::Conflict { .. }));
    // Another action, or no press at all: still asked, nothing chosen.
    let _ = workflows.readiness_action_route(&context, ReadinessAction::RecheckReadiness, 7);
    assert!(matches!(state(&workflows), ProgramState::Conflict { .. }));

    let press = ReadinessAction::UseProgram {
        emulator: "mame",
        side: ProgramSide::Chosen,
    };
    let _ = workflows.readiness_action_route(&context, press, 7);
    assert_eq!(state(&workflows), ProgramState::Use(Some(saved.clone())));
    assert_eq!(
        get_in_force("mame").and_then(|c| c.path().map(PathBuf::from)),
        Some(saved)
    );
    assert_eq!(
        workflows
            .app
            .emulator_readiness
            .emulator_setup_overrides
            .executable(mame),
        get_in_force("mame")
            .and_then(|c| c.path().map(|p| p.to_path_buf()))
            .as_deref()
    );
    set_in_memory_for_test("mame", None);
}
