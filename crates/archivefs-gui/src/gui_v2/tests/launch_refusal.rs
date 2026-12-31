//! What stopped a launch is seen where Play or Try once was pressed: without
//! scrolling, and without opening Activity.
use super::*;

const SIZE: [f32; 2] = [1024.0, 600.0];

fn seen(output: &egui::FullOutput, needle: &str) -> bool {
    fn visible(shape: &egui::Shape, clip: egui::Rect, needle: &str) -> bool {
        match shape {
            egui::Shape::Text(text) => {
                text.galley.text().contains(needle)
                    && clip.contains_rect(egui::Rect::from_min_size(text.pos, text.galley.size()))
            }
            egui::Shape::Vec(shapes) => shapes.iter().any(|s| visible(s, clip, needle)),
            _ => false,
        }
    }
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, SIZE.into());
    output
        .shapes
        .iter()
        .any(|s| visible(&s.shape, s.clip_rect.intersect(screen), needle))
}

#[test]
fn a_refused_launch_says_why_beside_its_button_wherever_the_page_was() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("game.crt");
    fs::write(&path, b"synthetic").unwrap();
    for wheel in [0.0, -5000.0] {
        let context = egui::Context::default();
        let mut app = fixture(&context);
        let mut game = archive(7, "Synthetic game", Some("Commodore 64"));
        game.absolute_path = path.clone();
        app.library = Arc::new(Library::new(vec![game]));
        app.artwork.index = Some(Arc::new(MediaIndex::default()));
        app.router.current = Route::Task {
            section: Section::Launch,
            game: 7,
        };
        for _ in 0..5 {
            frame(&context, &mut app, SIZE);
        }
        for _ in 0..5 {
            let events = vec![
                egui::Event::PointerMoved(egui::pos2(600.0, 400.0)),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, wheel),
                    modifiers: egui::Modifiers::NONE,
                    phase: egui::TouchPhase::Move,
                },
            ];
            frame_with(&context, &mut app, SIZE, events);
        }
        let says = "its settings line input_game_focus_toggle is there twice. Remove one";
        assert!(!seen(&frame(&context, &mut app, SIZE), says));
        app.native_workflows
            .as_mut()
            .expect("the Launch page is open")
            .launch_failed_for_test(
                7,
                "RetroArch failed to launch.",
                &format!("Spawn(Spawn(Custom {{ kind: Other, error: {says:?} }}))"),
            );
        // Scrolling into view is animated.
        let mut output = frame(&context, &mut app, SIZE);
        for _ in 0..60 {
            output = frame(&context, &mut app, SIZE);
        }
        for line in [
            "The emulator could not be started.",
            says,
            "EmuWiz did not change your game files. It is safe to try again once this is put right.",
            "Set up emulator",
        ] {
            assert!(seen(&output, line), "{line} ({wheel}): {:?}", text(&output));
        }
        app.router.current = Route::Task {
            section: Section::Launch,
            game: 8,
        };
        assert!(
            !seen(&frame(&context, &mut app, SIZE), says),
            "another game"
        );
    }
}

/// Owner, r12: "too many games fail to launch". A check that refused within
/// one frame left nothing on screen: Play seemed to do nothing.
#[test]
fn a_refusal_that_comes_before_the_next_frame_is_not_lost() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("game.gb");
    fs::write(&path, b"synthetic").unwrap();
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let mut game = archive(7, "Synthetic game", Some("Game Boy"));
    game.absolute_path = path.clone();
    app.library = Arc::new(Library::new(vec![game]));
    app.artwork.index = Some(Arc::new(MediaIndex::default()));
    app.router.current = Route::Task {
        section: Section::Launch,
        game: 7,
    };
    for _ in 0..5 {
        frame(&context, &mut app, SIZE);
    }
    let workflows = app.native_workflows.as_mut().unwrap();
    assert!(workflows.launch_attempt(7).is_none());
    workflows.refused_at_once_for_test(&path, "SameBoy was not started: the file changed");
    // What the program does first in every frame; `frame` only draws.
    workflows.poll(&context, &mut app.activity);
    let workflows = app.native_workflows.as_ref().unwrap();
    let attempt = workflows.launch_attempt(7).expect("the refusal is kept");
    assert!(attempt.never_started());
    assert!(attempt.why().contains("the file changed"));
}

/// "Check again" answers the refusals that ask for it, and only those: the old
/// failure stood under a finished check.
#[test]
fn check_again_ends_only_the_refusal_that_asked_for_it() {
    use crate::gui_v2::launch_readiness_summary::{AttemptTracker, LaunchFailure};
    use archivefs_core::launch::stop_cause::StopCause;
    for (stop, ends) in [
        (Some(StopCause::GameFileChanged), true),
        (Some(StopCause::GameNotRead), true),
        (Some(StopCause::EmulatorChanged), true),
        (Some(StopCause::IdentityChanged), false),
        (Some(StopCause::FirmwareMissing), false),
        (None, false),
    ] {
        let mut tracker = AttemptTracker::default();
        tracker.started();
        tracker.finished(
            Some(7),
            Some(LaunchFailure::new(None, "It was refused.".into()).because(stop)),
        );
        tracker.checked_again(8);
        assert!(tracker.for_game(7).is_some(), "another game's check");
        tracker.checked_again(7);
        assert_eq!(tracker.for_game(7).is_none(), ends, "{stop:?}");
    }
}

/// Game Details said "Ready to play" right above the refusal.
#[test]
fn the_details_badge_does_not_call_a_refused_game_ready() {
    use crate::gui_v2::launch_readiness_summary::{
        AttemptTracker, GameReadinessSummary, LaunchFailure, ReadinessFreshness, project, show,
        tests::{candidate, plan},
    };
    use archivefs_core::launch::{
        CandidatePreference, FirmwareReadiness, LaunchReadiness, stop_cause::StopCause,
    };
    let ready = candidate(
        LaunchReadiness::Ready,
        FirmwareReadiness::Verified,
        Vec::new(),
        Vec::new(),
        CandidatePreference::SoleEligible,
        Some("/made/up/game.cue"),
    );
    let mut summary = project(&plan(vec![ready]), ReadinessFreshness::Current);
    let draw = |summary: &GameReadinessSummary| {
        let context = egui::Context::default();
        text(&context.run(egui::RawInput::default(), |context| {
            egui::CentralPanel::default().show(context, |ui| {
                show(ui, summary, None);
            });
        }))
    };
    assert!(draw(&summary).iter().any(|line| line == "Ready to play"));
    let mut tracker = AttemptTracker::default();
    tracker.started();
    tracker.finished(
        Some(7),
        Some(LaunchFailure::new(None, "Changed.".into()).because(Some(StopCause::GameFileChanged))),
    );
    summary.attempt = tracker.for_game(7).cloned();
    let lines = draw(&summary);
    assert!(
        !lines.iter().any(|line| line == "Ready to play"),
        "{lines:?}"
    );
    assert!(
        lines.iter().any(|line| line.ends_with("Needs attention")),
        "{lines:?}"
    );
}
