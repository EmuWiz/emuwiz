use super::*;
use archivefs_core::launch::{VerifiedWHDLoadTarget, WHDLoadProfileInput, WhdloadPackageFormat};
use archivefs_core::patch_manager::{AmigaEmulatorKind, AmigaKickstartState};

pub(super) fn request() -> WHDLoadLaunchInput {
    // Deliberately blocked: retries must re-enter preflight, never run content.
    WHDLoadLaunchInput {
        #[cfg(target_os = "linux")]
        boot: Err("synthetic missing boot template".into()),
        identity: archivefs_core::launch::CanonicalIdentityStatus::Unknown,
        target: Some(VerifiedWHDLoadTarget {
            package_path: "/disposable/game.lha".into(),
            format: WhdloadPackageFormat::Lha,
        }),
        slave: None,
        profile: WHDLoadProfileInput {
            emulator: AmigaEmulatorKind::FsUae,
            profile_id: "synthetic".into(),
            executable: None,
            configuration: None,
            candidate_count: 1,
            eligible: false,
            kickstart: AmigaKickstartState::Missing,
            verified_identity: String::new(),
        },
    }
}

fn process() -> AmigaWHDLoadProcess {
    AmigaWHDLoadProcess::Running(
        archivefs_core::launch::spawn_amiga_whdload(
            archivefs_core::launch::process_spawn::PreparedProcessCommand {
                executable: "/bin/true".into(),
                arguments: vec![],
                working_directory: None,
            },
        )
        .unwrap(),
    )
}

fn state(stage: AmigaWHDLoadStage) -> AmigaWHDLoadLaunchState {
    AmigaWHDLoadLaunchState {
        claim: None,
        offer: None,
        tracked: Some(("/disposable/game.lha".into(), "fsuae".into(), stage)),
        stop: Default::default(),
    }
}

fn render(state: &mut AmigaWHDLoadLaunchState) -> egui::FullOutput {
    egui::Context::default().run(egui::RawInput::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            show_amiga_whdload_launch_action(ui, state, request());
        });
    })
}

fn contains(output: &egui::FullOutput, needle: &str) -> bool {
    fn text(shape: &egui::Shape, needle: &str) -> bool {
        match shape {
            egui::Shape::Text(t) => t.galley.text().contains(needle),
            egui::Shape::Vec(v) => v.iter().any(|s| text(s, needle)),
            _ => false,
        }
    }
    output.shapes.iter().any(|s| text(&s.shape, needle))
}

#[test]
fn panel_exit_preserves_history_and_offers_retry() {
    let mut state = state(AmigaWHDLoadStage::Exited(process()));
    let output = render(&mut state);
    assert!(contains(&output, "WHDLoad process exited"));
    assert!(contains(&output, "Retry FS-UAE WHDLoad"));
    assert!(matches!(
        state.tracked,
        Some((_, _, AmigaWHDLoadStage::Exited(_)))
    ));
}

#[test]
fn panel_failure_preserves_error_and_offers_retry() {
    let mut state = state(AmigaWHDLoadStage::Failed("synthetic failure".into()));
    let output = render(&mut state);
    assert!(contains(&output, "synthetic failure"));
    assert!(contains(&output, "Retry FS-UAE WHDLoad"));
    assert_eq!(state.failure_detail().as_deref(), Some("synthetic failure"));
}

#[test]
fn panel_active_preserves_process_without_retry() {
    let (sender, receiver) = mpsc::channel();
    for stage in [
        AmigaWHDLoadStage::Starting(receiver),
        AmigaWHDLoadStage::Running(process()),
    ] {
        let mut state = state(stage);
        let output = render(&mut state);
        assert!(!contains(&output, "Retry FS-UAE"));
        assert!(!contains(&output, "Launch FS-UAE"));
        assert!(state.is_active());
    }
    drop(sender);
}

#[test]
fn game_details_repeat_dispatch_reenters_preflight_after_exit_and_failure() {
    for stage in [
        AmigaWHDLoadStage::Exited(process()),
        AmigaWHDLoadStage::Failed("old error".into()),
    ] {
        let mut state = state(stage);
        // The same typed dispatch used by Game Details, independently of panel UI.
        TypedLaunchRequest::AmigaWHDLoad(request()).start(
            &mut RetroArchLaunchState::default(),
            &mut DolphinLaunchState::default(),
            &mut Pcsx2LaunchState::default(),
            &mut StandaloneLaunchState::default(),
            &mut state,
            None,
        );
        assert!(state.is_active());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while state.is_active() && std::time::Instant::now() < deadline {
            state.poll();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!state.is_active());
        assert_ne!(state.failure_detail().as_deref(), Some("old error"));
        assert!(
            state.failure_detail().is_some(),
            "fresh blocked input must refuse"
        );
        // Words, not the error as the program writes it.
        let why = state.failure_detail().unwrap();
        assert!(why.starts_with("WHDLoad launch blocked"), "{why}");
        let output = render(&mut state);
        assert!(contains(&output, "WHDLoad launch blocked"));
        assert!(!contains(&output, "AmigaWHDLoadLaunchError"));
    }
}

#[test]
fn shared_start_refuses_duplicates_even_after_selection_changes() {
    let (sender, receiver) = mpsc::channel();
    let mut state = state(AmigaWHDLoadStage::Starting(receiver));
    let original_path = state.tracked.as_ref().unwrap().0.clone();
    let mut other = request();
    other.target.as_mut().unwrap().package_path = "/disposable/other.lha".into();
    state.start(other);
    assert_eq!(state.tracked.as_ref().unwrap().0, original_path);
    assert!(state.is_active());
    drop(sender);
}

/// Both Amiga launchers read a WHDLoad package again at Play. An unchanged one
/// reaches the launcher's own preflight, which refuses this synthetic request.
#[test]
fn a_package_replaced_after_readiness_is_refused_at_play() {
    use crate::emulator_setup::media_checks::{self, tests as checks};
    for emulator in [AmigaEmulatorKind::Amiberry, AmigaEmulatorKind::FsUae] {
        for replaced in [false, true] {
            checks::while_drawing(move || {
                let dir = tempfile::tempdir().unwrap();
                let package = dir.path().join("game.lha");
                std::fs::write(&package, b"a WHDLoad package").unwrap();
                checks::until_known(|| media_checks::facts(&package));
                if replaced {
                    checks::replace(&package);
                }
                let mut request = request();
                request.profile.emulator = emulator;
                request.target.as_mut().unwrap().package_path = package;
                let mut state = AmigaWHDLoadLaunchState::default();
                state.start(request);
                for _ in 0..500 {
                    state.poll();
                    if let Some(refusal) = state.failure_detail() {
                        assert_eq!(refusal == media_checks::CHANGED_SINCE_CHECKED, replaced);
                        assert_eq!(
                            state.failure_stop() == Some(StopCause::GameFileChanged),
                            replaced
                        );
                        return;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                panic!("no answer");
            });
        }
    }
}

/// Blue's card says before Play that the saves are lost, only where they are:
/// for a WHDLoad game in FS-UAE, not in Amiberry and not for a disk game.
#[test]
fn the_play_card_says_that_the_saves_of_this_start_are_lost() {
    use crate::gui_v2::launch_readiness_summary::{
        ReadinessAction, ReadinessFreshness, compact, project,
        tests::{candidate, plan},
    };
    use archivefs_core::launch::{CandidatePreference, FirmwareReadiness};
    for (emulator, whdload, lost) in [
        (AmigaEmulatorKind::FsUae, true, true),
        (AmigaEmulatorKind::Amiberry, true, false),
        (AmigaEmulatorKind::FsUae, false, false),
    ] {
        let adapter_id = match emulator {
            AmigaEmulatorKind::Amiberry => "amiberry",
            AmigaEmulatorKind::FsUae => "fsuae",
        };
        let mut only = candidate(
            LaunchReadiness::Ready,
            FirmwareReadiness::Verified,
            vec![],
            vec![],
            CandidatePreference::SoleEligible,
            Some("/disposable/game"),
        );
        only.target = LaunchTarget::Standalone {
            adapter_id,
            profile_id: "synthetic".into(),
            profile_path: None,
        };
        let mut whdload_request = request();
        whdload_request.profile.emulator = emulator;
        let mut input = plan(vec![only]);
        let LaunchReadinessInput::Plan { amiga_whdload, .. } = &mut input else {
            unreachable!()
        };
        *amiga_whdload = Some(AmigaWHDLoadLaunchContext {
            requests: whdload
                .then(|| (adapter_id.into(), "synthetic".into(), whdload_request))
                .into_iter()
                .collect(),
            adf: vec![],
            ipf_zip: vec![],
            #[cfg(target_os = "linux")]
            amiberry_adf: vec![],
        });
        let summary = project(&input, ReadinessFreshness::Current);
        assert_eq!(summary.primary_action, Some(ReadinessAction::Play));
        let said = |text: &String| text == WHDLOAD_SAVES_NOT_KEPT;
        assert_eq!(summary.warnings.iter().any(said), lost, "{adapter_id}");
        let small = compact(&summary, false);
        assert_eq!(said(&small.reason), lost, "{adapter_id}: {}", small.reason);
        assert!(small.play_enabled);
    }
}
