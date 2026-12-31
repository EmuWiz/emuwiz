//! Behavioural coverage for the "why can't I play this?" journey.

use super::diagnosis::{
    Attempt, AttemptTracker, CHEAT_FILE_CHANGED, CHEAT_LAUNCH_REFUSED, Cause, StartFailure,
    classify_start_failure, mame_shortfall,
};
use super::*;
use archivefs_core::launch::{LaunchBlocker, LaunchContentRef, LaunchPlanSummary};
use std::path::PathBuf;

pub(super) fn blocked(
    kinds: &[LaunchBlockerKind],
    path: Option<&str>,
    firmware: FirmwareReadiness,
) -> LaunchCandidate {
    LaunchCandidate {
        target: LaunchTarget::Standalone {
            adapter_id: "duckstation",
            profile_id: "default".into(),
            profile_path: None,
        },
        content: LaunchContentRef {
            kind: None,
            container: None,
            resolved_path: path.map(PathBuf::from),
            requires_mount: false,
            provenance: "synthetic".into(),
        },
        firmware,
        blockers: kinds
            .iter()
            .map(|kind| LaunchBlocker::new(*kind, format!("technical detail for {kind:?}")))
            .collect(),
        warnings: vec![],
        readiness: if kinds.is_empty() {
            LaunchReadiness::Ready
        } else {
            LaunchReadiness::Blocked
        },
        preference: CandidatePreference::Undetermined,
    }
}

pub(super) fn plan(candidates: Vec<LaunchCandidate>) -> LaunchReadinessInput {
    LaunchReadinessInput::Plan {
        plan: LaunchPlan {
            platform_id: Some("PSX".into()),
            game_key: Some("SLUS-00000".into()),
            summary: LaunchPlanSummary {
                candidates: candidates.len(),
                ready: 0,
                ready_with_warnings: 0,
                blocked: candidates.len(),
            },
            candidates,
            media_topology: None,
        },
        retroarch: None,
        retroarch_scanned: true,
        standalone_scans_complete: true,
        dolphin: None,
        pcsx2: None,
        duckstation: None,
        ppsspp: None,
        rpcs3: None,
        xemu: None,
        xenia: None,
        melonds: None,
        cemu: None,
        flycast: None,
        xroar: None,
        azahar: None,
        vita3k: None,
        vice: None,
        amiga_whdload: None,
        #[cfg(target_os = "linux")]
        shadps4: None,
    }
}

fn summary_for(kinds: &[LaunchBlockerKind]) -> GameReadinessSummary {
    project(
        &plan(vec![blocked(
            kinds,
            Some("/g/game.bin"),
            FirmwareReadiness::NotRequired,
        )]),
        ReadinessFreshness::Current,
    )
}

fn render(
    summary: &GameReadinessSummary,
    size: [f32; 2],
    events: Vec<egui::Event>,
) -> Vec<(String, egui::Rect)> {
    let ctx = egui::Context::default();
    let output = ctx.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size.into())),
            events,
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                show(ui, summary, None);
            });
        },
    );
    fn walk(shape: &egui::Shape, out: &mut Vec<(String, egui::Rect)>) {
        match shape {
            egui::Shape::Text(t) => out.push((
                t.galley.text().to_string(),
                t.galley.rect.translate(t.pos.to_vec2()),
            )),
            egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    for clipped in &output.shapes {
        walk(&clipped.shape, &mut out);
    }
    out
}

fn text_of(summary: &GameReadinessSummary) -> String {
    render(summary, [1280.0, 800.0], vec![])
        .into_iter()
        .map(|(text, _)| text)
        .collect::<Vec<_>>()
        .join("\n")
}

const RAW_NAMES: &[&str] = &[
    "NoInstallationCandidate",
    "RequiredFirmwareMissing",
    "ContentNotResolved",
    "MediaTopologyBlocked",
    "DuckStationContentFormatUnsupported",
    "Blocker:",
];

#[test]
fn missing_emulator_is_explained_in_plain_words() {
    let mut empty = plan(vec![]);
    if let LaunchReadinessInput::Plan { plan, .. } = &mut empty {
        plan.candidates.clear();
    }
    let summary = project(&empty, ReadinessFreshness::Current);
    assert_eq!(summary.findings[0].cause, Cause::EmulatorMissing);
    let text = text_of(&summary);
    assert!(text.contains("No emulator is set up for this system"));
    assert!(text.contains("can't tell an uninstalled emulator from one it simply didn't detect"));
}

#[test]
fn emulator_problems_offer_emulator_setup_directly() {
    let summary = summary_for(&[LaunchBlockerKind::NoInstallationCandidate]);
    assert_eq!(summary.primary_action, Some(ReadinessAction::SetUpEmulator));
    assert!(text_of(&summary).contains("Set up emulator"));
    let moved = summary_for(&[LaunchBlockerKind::RetroArchExecutableMissing]);
    assert_eq!(moved.findings[0].cause, Cause::EmulatorSetupIncomplete);
    assert_eq!(moved.primary_action, Some(ReadinessAction::SetUpEmulator));
}

#[test]
fn missing_bios_explains_what_it_is_and_routes_to_bios_setup() {
    let summary = summary_for(&[LaunchBlockerKind::RequiredFirmwareMissing]);
    assert_eq!(summary.findings[0].cause, Cause::FirmwareMissing);
    let text = text_of(&summary);
    assert!(text.contains("startup software"));
    assert!(text.contains("legally obtained"));
    assert_eq!(summary.primary_action, Some(ReadinessAction::CheckFirmware));
}

#[test]
fn adapter_specific_firmware_blockers_are_still_firmware() {
    for kind in [
        LaunchBlockerKind::Rpcs3FirmwareUnavailable,
        LaunchBlockerKind::XRoarFirmwareMissing,
    ] {
        assert_eq!(
            summary_for(&[kind]).findings[0].cause,
            Cause::FirmwareMissing
        );
    }
}

#[test]
fn unsupported_game_format_says_the_file_itself_is_fine() {
    let summary = summary_for(&[LaunchBlockerKind::DuckStationContentFormatUnsupported]);
    assert_eq!(summary.findings[0].cause, Cause::FormatUnsupported);
    let text = text_of(&summary);
    assert!(text.contains("isn't supported for launching yet"));
    assert!(text.contains("nothing is wrong with it"));
}

#[test]
fn missing_or_moved_game_file_points_at_the_games_folder() {
    let summary = summary_for(&[LaunchBlockerKind::ContentNotResolved]);
    assert_eq!(summary.findings[0].cause, Cause::GameFileUnavailable);
    assert_eq!(
        summary.primary_action,
        Some(ReadinessAction::CheckGamesFolder)
    );
    assert!(text_of(&summary).contains("may have moved"));
}

#[test]
fn incomplete_or_contradictory_disc_set_routes_to_multi_disc_review() {
    let summary = summary_for(&[LaunchBlockerKind::MediaTopologyBlocked]);
    assert_eq!(summary.findings[0].cause, Cause::DiscSetProblem);
    assert_eq!(summary.primary_action, Some(ReadinessAction::ReviewDiscSet));
    assert!(text_of(&summary).contains("Review multi-disc set"));
}

#[test]
fn a_disc_set_that_needs_review_is_distinct_from_a_broken_one() {
    let review = summary_for(&[LaunchBlockerKind::MediaTopologyReviewRequired]);
    assert_eq!(review.findings[0].cause, Cause::DiscSetNeedsReview);
    assert_ne!(
        review.findings[0].title,
        summary_for(&[LaunchBlockerKind::MediaTopologyBlocked]).findings[0].title
    );
}

#[test]
fn unsupported_platform_is_not_confused_with_an_unknown_refusal() {
    let unsupported = summary_for(&[LaunchBlockerKind::DuckStationPlatformMismatch]);
    assert_eq!(unsupported.findings[0].cause, Cause::PlatformUnsupported);
    assert_eq!(unsupported.findings[0].fix, None);
    let unknown = summary_for(&[LaunchBlockerKind::CandidateBlocked]);
    assert_eq!(unknown.findings[0].cause, Cause::SafetyRefusal);
    assert!(text_of(&unknown).contains("can't determine more than that"));
}

#[test]
fn a_stale_result_offers_recheck_and_will_not_reuse_the_old_approval() {
    let summary = project(
        &plan(vec![blocked(
            &[],
            Some("/g/game.bin"),
            FirmwareReadiness::NotRequired,
        )]),
        ReadinessFreshness::Stale,
    );
    assert_eq!(
        summary.primary_action,
        Some(ReadinessAction::RecheckReadiness)
    );
    let text = text_of(&summary);
    assert_eq!(
        action_label(ReadinessAction::RecheckReadiness),
        "Check again"
    );
    assert!(text.contains("Check again"));
    assert!(text.contains("will not reuse an old approval"));
}

#[test]
fn launch_plan_safety_refusal_is_reported_as_a_refusal_not_a_failure() {
    let summary = summary_for(&[LaunchBlockerKind::CandidateBlocked]);
    assert_eq!(summary.findings[0].cause, Cause::SafetyRefusal);
    assert!(text_of(&summary).contains("declined to build a launch"));
    assert_eq!(
        classify_start_failure("Preflight(Refused)"),
        StartFailure::Refused
    );
}

#[test]
fn failed_process_start_is_distinct_from_a_readiness_refusal() {
    let mut summary = project(
        &plan(vec![blocked(
            &[],
            Some("/g/game.bin"),
            FirmwareReadiness::NotRequired,
        )]),
        ReadinessFreshness::Current,
    );
    summary.attempt = Some(Attempt::CouldNotStart {
        cause: classify_start_failure("Spawn(Os { code: 2, kind: NotFound, message: \"x\" })"),
        reason: String::new(),
        technical: "Spawn(Os { code: 2, kind: NotFound })".into(),
    });
    let text = text_of(&summary);
    assert!(text.contains("The emulator could not be started."));
    assert!(text.contains("may not be where EmuWiz expected it"));
    assert!(text.contains("not a confirmed diagnosis"));
    for claim in ["crashed", "failed internally", "unsupported version"] {
        assert!(!text.contains(claim), "must not claim: {claim}");
    }
    assert!(text.contains("EmuWiz did not change your game files"));
    assert!(!text.contains("NotFound"));
    assert_eq!(
        classify_start_failure("Os { kind: PermissionDenied }"),
        StartFailure::PermissionDenied
    );
}

#[test]
fn an_emulator_that_closes_immediately_is_described_without_guessing() {
    let mut tracker = AttemptTracker::default();
    tracker.started();
    tracker.finished(Some(7), None);
    let attempt = tracker
        .for_game(7)
        .cloned()
        .expect("quick exit is remembered");
    assert!(matches!(attempt, Attempt::EndedQuickly { .. }));
    assert!(
        tracker.for_game(8).is_none(),
        "never shown for another game"
    );
    let mut summary = summary_for(&[]);
    summary.attempt = Some(attempt);
    let text = text_of(&summary);
    assert!(text.contains(super::diagnosis::QUICK_CLOSE_EMULATOR));
    assert!(text.contains("If you closed it yourself, there's nothing to do."));
    assert_eq!(
        super::diagnosis::quick_close_headline("The emulator"),
        super::diagnosis::QUICK_CLOSE_EMULATOR
    );
    for claim in [
        "crashed",
        "failed",
        "exit reason",
        "confirm a normal launch",
    ] {
        assert!(!text.contains(claim), "must not claim: {claim}");
    }
    assert!(attempt_details(&summary).contains("not a backend result"));
}

#[test]
fn primary_text_never_shows_internal_names_but_details_keep_them() {
    let summary = summary_for(&[
        LaunchBlockerKind::NoInstallationCandidate,
        LaunchBlockerKind::RequiredFirmwareMissing,
        LaunchBlockerKind::ContentNotResolved,
    ]);
    let text = text_of(&summary);
    for raw in RAW_NAMES {
        assert!(!text.contains(raw), "primary UI leaked {raw}");
    }
    assert!(!text.contains("technical detail for"));
    let technical: Vec<_> = summary
        .findings
        .iter()
        .flat_map(|finding| finding.technical.iter())
        .collect();
    assert!(
        technical
            .iter()
            .any(|line| line.contains("RequiredFirmwareMissing"))
    );
}

#[test]
fn blocked_and_ready_states_say_checking_changes_nothing() {
    assert!(
        text_of(&summary_for(&[LaunchBlockerKind::NoInstallationCandidate]))
            .contains("Your game was not changed")
    );
    let ready = project(
        &plan(vec![blocked(
            &[],
            Some("/g/game.bin"),
            FirmwareReadiness::NotRequired,
        )]),
        ReadinessFreshness::Current,
    );
    assert!(text_of(&ready).contains("does not change your game files"));
}

#[test]
fn several_blockers_are_all_listed_up_front_most_actionable_first() {
    let summary = summary_for(&[
        LaunchBlockerKind::RequiredFirmwareMissing,
        LaunchBlockerKind::NoInstallationCandidate,
        LaunchBlockerKind::ContentNotResolved,
    ]);
    assert_eq!(summary.findings.len(), 3);
    assert_eq!(summary.findings[0].cause, Cause::GameFileUnavailable);
    let text = text_of(&summary);
    assert!(text.contains("3 things need attention"));
    for finding in &summary.findings {
        assert!(text.contains(finding.title));
    }
}

#[test]
fn once_the_blocker_is_resolved_the_card_is_ready_to_play() {
    let ready = project(
        &plan(vec![blocked(
            &[],
            Some("/g/game.bin"),
            FirmwareReadiness::NotRequired,
        )]),
        ReadinessFreshness::Current,
    );
    assert_eq!(ready.status, ReadinessPresentationState::Ready);
    assert_eq!(ready.primary_action, Some(ReadinessAction::Play));
    assert!(ready.findings.is_empty());
    assert!(text_of(&ready).contains("EmuWiz can now prepare this game for DuckStation"));
}

#[test]
fn escape_does_not_get_swallowed_or_trigger_an_action() {
    let summary = summary_for(&[LaunchBlockerKind::NoInstallationCandidate]);
    let escape = vec![egui::Event::Key {
        key: egui::Key::Escape,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    }];
    let before = render(&summary, [1280.0, 800.0], vec![]).len();
    let after = render(&summary, [1280.0, 800.0], escape).len();
    assert_eq!(
        before, after,
        "the inline card is non-modal and ignores Escape"
    );
}

#[test]
fn compact_window_keeps_the_explanation_and_fix_within_the_width() {
    let summary = summary_for(&[
        LaunchBlockerKind::RequiredFirmwareMissing,
        LaunchBlockerKind::ContentNotResolved,
    ]);
    let rendered = render(&summary, [700.0, 520.0], vec![]);
    for needle in ["Check games folder", "2 things need attention"] {
        let (_, rect) = rendered
            .iter()
            .find(|(text, _)| text.contains(needle))
            .unwrap_or_else(|| panic!("{needle} missing at 700x520"));
        assert!(rect.max.x <= 700.0, "{needle} runs past the window edge");
    }
}

fn attempt_details(summary: &GameReadinessSummary) -> String {
    summary
        .attempt
        .as_ref()
        .map(Attempt::technical)
        .unwrap_or_default()
}

#[test]
fn a_failed_launch_says_in_words_what_the_launch_said() {
    let says = |message, technical: &str| LaunchFailure::new(message, technical.into()).reason;
    assert_eq!(
        says(
            Some("RetroArch failed to launch."),
            "Spawn(Spawn(Custom { kind: Other, error: \"set \\\"Game Focus\\\" first\" }))"
        ),
        "RetroArch failed to launch. set \"Game Focus\" first"
    );
    assert_eq!(
        says(
            None,
            "Preflight(E { kind: CoreMissing, detail: \"/c.so is gone\" })"
        ),
        "/c.so is gone"
    );
    assert_eq!(
        says(
            None,
            "Os { code: 2, kind: NotFound, message: \"No such file\" }"
        ),
        "No such file"
    );
    // Already a sentence, and one with nothing to say.
    assert_eq!(
        says(None, "VICE (x64sc) was refused."),
        "VICE (x64sc) was refused."
    );
    assert_eq!(says(None, "Spawn(Other)"), "");
    // Words and a rendered error together: only the words are shown.
    for (technical, shown) in [
        (
            "DuckStation could not be started: Spawn(Os { code: 2, kind: NotFound, message: \"No such file\" })",
            "DuckStation could not be started: No such file",
        ),
        (
            "MAME was not started: Preflight(Missing)",
            "MAME was not started.",
        ),
        (
            "melonDS was not started: ContentNotFound: the file is gone",
            "melonDS was not started: the file is gone",
        ),
        (
            "VICE was not started: no core (CoreMissing)",
            "VICE was not started: no core",
        ),
        (
            "Put it in /roms (USA). Then retry.",
            "Put it in /roms (USA). Then retry.",
        ),
        ("Spawn(Custom { error: \"inner Raw(Bad)\" })", ""),
        // Rendered twice.
        (
            "\"VICE was not started: \\\"x64sc\\\" is missing (CoreMissing)\"",
            "VICE was not started: \"x64sc\" is missing",
        ),
        (
            "\"Preflight(X { kind: CoreMissing, detail: \\\"no BIOS\\\" })\"",
            "no BIOS",
        ),
        ("\"Preflight(Missing)\"", ""),
        (
            "cannot read /roms/Game(USA).crt",
            "cannot read /roms/Game(USA).crt",
        ),
        ("missing: Game(USA).crt", "missing: Game(USA).crt"),
        (
            "It failed. Technical detail: Spawn(Os { code: 2 })",
            "It failed.",
        ),
    ] {
        assert_eq!(says(None, technical), shown);
    }
    // Nothing is added to what the launch said: no path, name or secret.
    assert_eq!(says(Some("It failed."), "Spawn(Other)"), "It failed.");
}

/// Owner, r12: "Stop directing users to Emulator Setup when the actual failure
/// is game identification."
#[test]
fn a_game_that_could_not_be_identified_again_never_leads_to_emulator_setup() {
    use archivefs_core::launch::stop_cause::StopCause;
    let said = "DuckStation was not started: fresh identity re-inspection produced Unknown.";
    let after = |stop| {
        let mut tracker = AttemptTracker::default();
        tracker.started();
        tracker.finished(
            Some(7),
            Some(LaunchFailure::new(None, said.into()).because(stop)),
        );
        tracker.for_game(7).cloned().unwrap()
    };
    for stop in [StopCause::IdentityUnknown, StopCause::IdentityChanged] {
        let attempt = after(Some(stop));
        assert_eq!(attempt.fix(), ReadinessAction::ReviewIdentity);
        assert!(attempt.never_started());
        assert!(attempt.why().contains("Your emulator is not the problem"));
        for words in [attempt.title(), attempt.why(), &attempt.card_words()] {
            assert!(!words.contains("re-inspection"), "{words}");
            assert!(!words.contains("could not be started"), "{words}");
        }
        assert!(attempt.technical().contains("re-inspection"));
        let mut summary = summary_for(&[]);
        summary.attempt = Some(attempt.clone());
        assert!(
            compact(&summary, false).reason.starts_with(attempt.title()),
            "the card says the same"
        );
    }
    // Only an emulator that is missing or badly set up leads to its setup.
    for (stop, action) in [
        (
            StopCause::GameFileMissing,
            ReadinessAction::CheckGamesFolder,
        ),
        (StopCause::GameNotRead, ReadinessAction::RecheckReadiness),
        (
            StopCause::GameFileChanged,
            ReadinessAction::RecheckReadiness,
        ),
        (
            StopCause::EmulatorChanged,
            ReadinessAction::RecheckReadiness,
        ),
        (StopCause::FirmwareMissing, ReadinessAction::CheckFirmware),
        (StopCause::FormNotStartable, ReadinessAction::ReviewProblem),
        (StopCause::Other, ReadinessAction::OpenActivity),
        (StopCause::EmulatorMissing, ReadinessAction::SetUpEmulator),
        (StopCause::EmulatorSettings, ReadinessAction::SetUpEmulator),
    ] {
        assert_eq!(after(Some(stop)).fix(), action, "{stop:?}");
    }
    // A refusal that named no cause does not blame the emulator either.
    assert_eq!(after(None).fix(), ReadinessAction::OpenActivity);
}

#[test]
fn an_unrecognised_start_error_gets_no_guessed_cause() {
    let attempt = Attempt::CouldNotStart {
        cause: classify_start_failure("something unexpected"),
        reason: String::new(),
        technical: "something unexpected".into(),
    };
    assert_eq!(attempt.hint(), None);
    assert!(attempt.why().contains("did not start"));
    assert_eq!(attempt.technical(), "something unexpected");
}

// ---- exact words for blockers whose meaning is known precisely ----

fn blocked_on(adapter_id: &'static str, kinds: &[LaunchBlockerKind]) -> GameReadinessSummary {
    let mut candidate = blocked(kinds, Some("/g/game"), FirmwareReadiness::NotRequired);
    candidate.target = LaunchTarget::Standalone {
        adapter_id,
        profile_id: "default".into(),
        profile_path: None,
    };
    project(&plan(vec![candidate]), ReadinessFreshness::Current)
}

#[test]
fn an_xbox_game_that_is_not_a_disc_image_is_told_what_xemu_needs() {
    let summary = blocked_on("xemu", &[LaunchBlockerKind::XemuContentFormatUnsupported]);
    let finding = &summary.findings[0];
    assert_eq!(finding.cause, Cause::FormatUnsupported);
    assert_eq!(
        finding.title,
        "xemu can only start an Xbox disc image (.iso)"
    );
    let text = text_of(&summary);
    assert!(text.contains("ZIP archive"));
    assert!(text.contains("Your file is fine and nothing was changed"));
    assert!(text.contains("Extract or convert it to an .iso disc image"));
    assert!(!text.contains("isn't supported for launching yet"));
    assert_eq!(
        summary.primary_action,
        Some(ReadinessAction::CheckGamesFolder)
    );
}

#[test]
fn a_ps3_install_package_is_told_to_install_it_in_rpcs3() {
    let summary = blocked_on("rpcs3", &[LaunchBlockerKind::Rpcs3ContentFormatUnsupported]);
    assert_eq!(summary.findings[0].cause, Cause::FormatUnsupported);
    assert_eq!(
        summary.findings[0].title,
        "RPCS3 can't start this PS3 file directly"
    );
    let text = text_of(&summary);
    assert!(text.contains("A .pkg file is an installer, not the game itself"));
    assert!(text.contains("File > Install Packages/Raps/Edats"));
    assert!(!text.contains("isn't supported for launching yet"));
}

#[test]
fn rpcs3_without_confirmed_system_software_names_the_file_and_the_menu() {
    let summary = blocked_on("rpcs3", &[LaunchBlockerKind::Rpcs3FirmwareUnavailable]);
    assert_eq!(summary.findings[0].cause, Cause::FirmwareMissing);
    let text = text_of(&summary);
    assert!(text.contains("RPCS3 needs the PlayStation 3 system software"));
    assert!(text.contains("PS3UPDAT.PUP"));
    assert!(text.contains("File > Install Firmware"));
    assert_eq!(summary.primary_action, Some(ReadinessAction::CheckFirmware));
}

/// These three were grouped by name as "EmuWiz can't safely prepare this
/// launch": a missing Kickstart was reported as an unexplained refusal.
#[test]
fn a_missing_amiga_kickstart_is_firmware_with_its_own_fix_not_a_safety_refusal() {
    for kind in [
        LaunchBlockerKind::FsUaeKickstartUnavailable,
        LaunchBlockerKind::AmiberryKickstartUnavailable,
        LaunchBlockerKind::WhdloadKickstartUnavailable,
    ] {
        let summary = blocked_on("fsuae", &[kind]);
        assert_eq!(summary.findings.len(), 1, "{kind:?}");
        assert_eq!(
            summary.findings[0].cause,
            Cause::FirmwareMissing,
            "{kind:?}"
        );
        assert_eq!(
            summary.findings[0].title,
            "The Amiga emulator has no Kickstart ROM it can use"
        );
        let text = text_of(&summary);
        assert!(text.contains("the kickstart_file setting or its Kickstarts folder"));
        assert!(text.contains("EmuWiz never supplies one"));
        assert!(
            !text.contains("can't safely prepare this launch"),
            "{kind:?}"
        );
        assert_eq!(summary.primary_action, Some(ReadinessAction::CheckFirmware));
    }
}

/// Seen in Blue on a copy of the maintainer's library with the Kickstart
/// folder hidden: the WHDLoad route reports plain missing firmware.
#[test]
fn missing_firmware_on_an_amiga_emulator_is_explained_as_a_kickstart() {
    for adapter in ["amiga_whdload", "fsuae", "amiberry"] {
        let summary = blocked_on(adapter, &[LaunchBlockerKind::RequiredFirmwareMissing]);
        assert_eq!(
            summary.findings[0].title, "The Amiga emulator has no Kickstart ROM it can use",
            "{adapter}"
        );
        assert_eq!(summary.primary_action, Some(ReadinessAction::CheckFirmware));
    }
}

#[test]
fn missing_firmware_on_retroarchs_amiga_core_names_its_system_folder() {
    use archivefs_core::emulator_environment::retroarch::{ProfileKind, ProfileRef, ProfileScope};
    let core = |platform_id| {
        let mut candidate = blocked(
            &[LaunchBlockerKind::RequiredFirmwareMissing],
            Some("/g/game.lha"),
            FirmwareReadiness::Missing,
        );
        candidate.target = LaunchTarget::RetroArchCore {
            profile: ProfileRef {
                profile_kind: ProfileKind::Native,
                scope: ProfileScope::User,
            },
            core_stem: "puae".into(),
            platform_id,
        };
        project(&plan(vec![candidate]), ReadinessFreshness::Current)
    };
    let amiga = core("Amiga");
    assert_eq!(
        amiga.findings[0].title,
        "RetroArch's Amiga core has no Kickstart ROM it can use"
    );
    assert!(text_of(&amiga).contains("RetroArch's system folder"));
    let other = core("PSX");
    assert_eq!(
        other.findings[0].title,
        "Console startup software (BIOS / firmware) is needed"
    );
}

#[test]
fn amiga_ipf_and_missing_settings_point_at_the_emulator_setup() {
    for (kind, title, phrase) in [
        (
            LaunchBlockerKind::FsUaeIpfBackendUnavailable,
            "This disk image (.ipf) needs the emulator's IPF plug-in",
            "CAPS, also called capsimg",
        ),
        (
            LaunchBlockerKind::AmiberryIpfBackendUnavailable,
            "This disk image (.ipf) needs the emulator's IPF plug-in",
            "Your file is fine and nothing was changed",
        ),
        (
            LaunchBlockerKind::FsUaeProfileRequired,
            "The Amiga emulator has no settings EmuWiz can use",
            "save a configuration with your Amiga model and Kickstart",
        ),
        (
            LaunchBlockerKind::AmiberryProfileRequired,
            "The Amiga emulator has no settings EmuWiz can use",
            "Open the emulator once",
        ),
    ] {
        let summary = blocked_on("fsuae", &[kind]);
        assert_eq!(
            summary.findings[0].cause,
            Cause::EmulatorSetupIncomplete,
            "{kind:?}"
        );
        assert_eq!(summary.findings[0].title, title, "{kind:?}");
        let text = text_of(&summary);
        assert!(text.contains(phrase), "{kind:?}");
        assert!(
            !text.contains("can't safely prepare this launch"),
            "{kind:?}"
        );
        assert_eq!(summary.primary_action, Some(ReadinessAction::SetUpEmulator));
    }
}

#[test]
fn a_missing_amiga_helper_program_is_named_and_offers_check_again() {
    let mut candidate = blocked(
        &[
            LaunchBlockerKind::WhdloadHelperMissing,
            LaunchBlockerKind::WhdloadKickstartUnavailable,
        ],
        Some("/g/game.lha"),
        FirmwareReadiness::NotRequired,
    );
    candidate.target = LaunchTarget::Standalone {
        adapter_id: "amiberry",
        profile_id: "default".into(),
        profile_path: None,
    };
    candidate.blockers[0].detail =
        "Amiberry does not have the Amiga helper program WHDLoad. Press Check again here.".into();
    let summary = project(&plan(vec![candidate]), ReadinessFreshness::Current);
    let finding = &summary.findings[0];
    assert_eq!(finding.title, "An Amiga file this game needs is missing");
    assert!(
        finding
            .missing
            .as_deref()
            .is_some_and(|said| said.contains("helper program WHDLoad"))
    );
    assert_eq!(
        summary.primary_action,
        Some(ReadinessAction::RecheckReadiness)
    );
}

/// The page said only "The emulator setup is incomplete" of an Amiga emulator
/// whose program was not found.
#[test]
fn a_missing_amiga_emulator_program_is_said_first_with_one_button() {
    let mut candidate = blocked(
        &[
            LaunchBlockerKind::WhdloadHelperMissing,
            LaunchBlockerKind::WhdloadExecutableMissing,
        ],
        Some("/g/game.lha"),
        FirmwareReadiness::NotRequired,
    );
    candidate.target = LaunchTarget::Standalone {
        adapter_id: "amiberry",
        profile_id: "default".into(),
        profile_path: None,
    };
    candidate.blockers[1].detail = "EmuWiz found no Amiberry program.".into();
    let summary = project(&plan(vec![candidate]), ReadinessFreshness::Current);
    // Two different blockers, two sentences: the missing program is said
    // first (with its one button), the missing helper after it.
    assert_eq!(summary.findings.len(), 2, "{:?}", summary.findings);
    let finding = &summary.findings[0];
    assert_eq!(
        finding.title,
        "The Amiga emulator's program is missing or not chosen"
    );
    assert_eq!(
        finding.missing.as_deref(),
        Some("EmuWiz found no Amiberry program")
    );
    assert_eq!(finding.fixes().len(), 1);
    assert_eq!(summary.primary_action, Some(ReadinessAction::SetUpEmulator));
}

#[test]
fn helper_files_that_could_not_be_checked_are_never_called_ready() {
    let mut candidate = blocked(&[], Some("/g/game.lha"), FirmwareReadiness::NotRequired);
    candidate.readiness = LaunchReadiness::ReadyWithWarnings;
    candidate
        .warnings
        .push(archivefs_core::launch::LaunchWarning::new(
            archivefs_core::launch::LaunchWarningKind::WhdloadHelperNotChecked,
            "Not checked: why",
        ));
    let summary = project(&plan(vec![candidate]), ReadinessFreshness::Current);
    assert_eq!(summary.headline, "Not checked");
    assert_eq!(summary_label(&summary), "Not checked");
    assert_eq!(summary.explanation, "Not checked: why");
    assert_eq!(summary.primary_action, Some(ReadinessAction::Play));
}

/// `WhdloadProfileMissing` also stands for a refused WHDLoad boot preparation,
/// so it must not tell the person to save emulator settings.
#[test]
fn a_whdload_profile_refusal_keeps_the_general_words() {
    let summary = blocked_on("amiga_whdload", &[LaunchBlockerKind::WhdloadProfileMissing]);
    assert_eq!(summary.findings[0].cause, Cause::SafetyRefusal);
    assert!(!text_of(&summary).contains("has no settings EmuWiz can use"));
}

#[test]
fn xemu_system_files_are_named_and_other_emulators_keep_the_general_words() {
    let xemu = blocked_on("xemu", &[LaunchBlockerKind::RequiredFirmwareMissing]);
    assert_eq!(xemu.findings[0].title, "xemu needs its Xbox system files");
    let text = text_of(&xemu);
    assert!(text.contains("the MCPX boot ROM, a flash BIOS, an EEPROM and a hard disk image"));
    assert_eq!(xemu.primary_action, Some(ReadinessAction::CheckFirmware));

    let other = summary_for(&[LaunchBlockerKind::RequiredFirmwareMissing]);
    assert_eq!(
        other.findings[0].title,
        "Console startup software (BIOS / firmware) is needed"
    );

    // The firmware state alone (no named blocker) reads the same way for xemu.
    let mut candidate = blocked(
        &[LaunchBlockerKind::XemuBindingUnavailable],
        Some("/g/game.iso"),
        FirmwareReadiness::Missing,
    );
    candidate.target = LaunchTarget::Standalone {
        adapter_id: "xemu",
        profile_id: "default".into(),
        profile_path: None,
    };
    let state_only = project(&plan(vec![candidate]), ReadinessFreshness::Current);
    assert!(
        state_only
            .findings
            .iter()
            .any(|finding| finding.title == "xemu needs its Xbox system files")
    );
}

#[test]
fn blockers_of_one_cause_share_one_finding_and_the_exact_words_win_in_either_order() {
    for kinds in [
        [
            LaunchBlockerKind::FsUaeKickstartUnavailable,
            LaunchBlockerKind::RequiredFirmwareMissing,
        ],
        [
            LaunchBlockerKind::RequiredFirmwareMissing,
            LaunchBlockerKind::FsUaeKickstartUnavailable,
        ],
    ] {
        let summary = blocked_on("fsuae", &kinds);
        assert_eq!(summary.findings.len(), 1, "{kinds:?}");
        assert_eq!(
            summary.findings[0].title,
            "The Amiga emulator has no Kickstart ROM it can use"
        );
        assert_eq!(summary.findings[0].technical.len(), 2);
    }
}

/// Stage B demo defect (2026-12-02): a refused Play with cheats read as
/// "The emulator could not be started" with Set up emulator, though nothing
/// was wrong with the emulator. It now says EmuWiz stopped before starting
/// and offers Play without cheats.
#[test]
fn a_refused_cheat_launch_offers_play_without_cheats() {
    let technical = "RetroArch was not started: 0 of 1 cheats could be prepared";
    let attempt = Attempt::CouldNotStart {
        cause: classify_start_failure(technical),
        reason: String::new(),
        technical: technical.into(),
    };
    assert_eq!(attempt.title(), "Play with cheats did not start.");
    assert!(attempt.why().contains("nothing ran"));
    assert_eq!(attempt.fix(), ReadinessAction::PlayWithoutCheats);
    assert_eq!(attempt.hint(), None);
    assert_eq!(attempt.technical(), technical);
    // The usual reason after a game was played is said, not left to the details.
    let technical = format!("{CHEAT_LAUNCH_REFUSED}{CHEAT_FILE_CHANGED}.");
    let changed = Attempt::CouldNotStart {
        cause: classify_start_failure(&technical),
        reason: String::new(),
        technical,
    };
    assert!(changed.why().contains("tick the cheats you want again"));
    assert!(!changed.why().contains("Technical details"));
    // An ordinary failed start is unchanged.
    let other = Attempt::CouldNotStart {
        cause: classify_start_failure("NotFound"),
        reason: String::new(),
        technical: "NotFound".into(),
    };
    assert_eq!(other.fix(), ReadinessAction::SetUpEmulator);
}

#[test]
fn a_missing_retroarch_core_is_named_and_keeps_its_fix() {
    use archivefs_core::emulator_environment::retroarch::{ProfileKind, ProfileRef, ProfileScope};
    let mut candidate = blocked(
        &[LaunchBlockerKind::CoreMissing],
        Some("/g/game.bin"),
        FirmwareReadiness::NotRequired,
    );
    candidate.target = LaunchTarget::RetroArchCore {
        profile: ProfileRef {
            profile_kind: ProfileKind::Native,
            scope: ProfileScope::User,
        },
        core_stem: "swanstation_libretro".into(),
        platform_id: "PSX",
    };
    let summary = project(&plan(vec![candidate]), ReadinessFreshness::Current);
    let finding = &summary.findings[0];
    assert_eq!(finding.cause, Cause::EmulatorSetupIncomplete);
    assert_eq!(
        finding.missing.as_deref(),
        Some("Missing RetroArch core: swanstation_libretro")
    );
    assert_eq!(summary.primary_action, Some(ReadinessAction::SetUpEmulator));
    assert!(text_of(&summary).contains("Missing RetroArch core: swanstation_libretro"));
    // Other causes never claim a core.
    assert_eq!(
        summary_for(&[LaunchBlockerKind::CoreMissing]).findings[0].missing,
        None,
        "a standalone emulator names no RetroArch core"
    );
}

/// #753 acceptance (05ca84d5): a game its emulator refuses for a reason of
/// its own showed "The emulator setup is incomplete…" on the Library card
/// (Mesen, Amiberry) or nothing at all (Atari800, Caprice32, which refuse
/// when Play is pressed). The card now leads with the real reason.
#[test]
fn the_library_card_says_the_real_reason_a_game_file_was_refused() {
    const GENERIC: &str = "The emulator setup is incomplete";
    let not_eligible = LaunchBlocker::new(
        LaunchBlockerKind::ProfileIneligible,
        "the discovered profile is not eligible",
    );
    let multi_disk = "This ADF may be one disk of a multi-disk set (disk numbers, or other disk images beside it that EmuWiz cannot rule out). Multi-disk games need an explicit disk set and are not started from one disk.";
    let profile_reason = "Your Amiberry profile is set up as 'CD32'; an Amiga floppy game needs an ordinary Amiga model";
    let unverifiable =
        "Hallway.zip holds more than one file, so Mesen cannot be given one verified game.";
    use ReadinessPresentationState as State;
    for (adapter, blockers, reason, status) in [
        (
            "mesen",
            vec![
                LaunchBlocker::new(
                    LaunchBlockerKind::MesenContentFormatUnsupported,
                    format!(
                        "{unverifiable} {}",
                        crate::emulator_setup::mesen::NOTHING_CHANGED
                    ),
                ),
                not_eligible.clone(),
            ],
            unverifiable,
            State::Blocked,
        ),
        // A refused game file: never "Emulator needed" (owner instruction
        // 15: the badge reflects the actual problem).
        (
            "amiberry",
            vec![LaunchBlocker::new(
                LaunchBlockerKind::AmiberryContentFormatUnsupported,
                multi_disk,
            )],
            multi_disk,
            State::Blocked,
        ),
        // A profile Amiberry cannot be started with is a setup problem.
        (
            "amiberry",
            vec![LaunchBlocker::new(
                LaunchBlockerKind::ProfileIneligible,
                profile_reason,
            )],
            profile_reason,
            State::NeedsEmulator,
        ),
    ] {
        let mut candidate = blocked(&[], Some("/g/game.bin"), FirmwareReadiness::NotRequired);
        candidate.target = LaunchTarget::Standalone {
            adapter_id: adapter,
            profile_id: "default".into(),
            profile_path: None,
        };
        candidate.blockers = blockers;
        candidate.readiness = LaunchReadiness::Blocked;
        let summary = project(&plan(vec![candidate]), ReadinessFreshness::Current);
        let card = compact(&summary, false);
        assert!(card.reason.contains(reason), "{adapter}: {}", card.reason);
        assert!(!card.reason.contains(GENERIC), "{adapter}: {}", card.reason);
        assert!(!card.reason.contains(".."), "{adapter}: {}", card.reason);
        assert!(!card.play_enabled, "{adapter}");
        assert_eq!(card.more_findings, 0, "{adapter}: one reason, said once");
        assert_eq!(summary.status, status, "{adapter}: {reason}");
        assert_eq!(card.badge, status_label(status), "{adapter}: {reason}");
    }
    // An Amiberry profile that is simply not eligible keeps the general words.
    let mut plain = blocked(&[], Some("/g/game.adf"), FirmwareReadiness::NotRequired);
    plain.target = LaunchTarget::Standalone {
        adapter_id: "amiberry",
        profile_id: "default".into(),
        profile_path: None,
    };
    plain.blockers = vec![not_eligible];
    plain.readiness = LaunchReadiness::Blocked;
    let summary = project(&plan(vec![plain]), ReadinessFreshness::Current);
    assert!(compact(&summary, false).reason.contains(GENERIC));

    // Atari800 and Caprice32 check the file when Play is pressed.
    for said in [
        "Atari800 was not started: Not a supported small ATR/XFD floppy envelope, or Atari800 would dispatch these bytes as another file type",
        "Caprice32 was not started: the disk image is not a CPCEMU DSK",
    ] {
        let mut summary = summary_for(&[]);
        let before = compact(&summary, false);
        assert!(!before.reason.contains(said));
        let mut tracker = AttemptTracker::default();
        tracker.started();
        tracker.finished(Some(7), Some(LaunchFailure::new(None, said.into())));
        summary.attempt = tracker.for_game(7).cloned();
        let card = compact(&summary, false);
        // The card leads with "<Emulator> could not be started: <why>" (the
        // wording the readiness summary gives every refused start).
        let shown = said.replacen(" was not started", " could not be started", 1);
        assert!(card.reason.contains(&shown), "{}", card.reason);
        assert!(!card.reason.contains(said), "{}", card.reason);
        assert_eq!(card.play_enabled, before.play_enabled, "Play is unchanged");
    }
    // A refused cheat launch does not speak for the game itself.
    let mut summary = summary_for(&[]);
    let before = compact(&summary, false).reason;
    summary.attempt = Some(Attempt::CouldNotStart {
        cause: StartFailure::CheatsRefused,
        reason: "RetroArch was not started: the cheat file changed".into(),
        technical: String::new(),
    });
    assert_eq!(compact(&summary, false).reason, before);
}

fn mame_candidate(kinds: &[LaunchBlockerKind]) -> LaunchCandidate {
    let mut candidate = blocked(kinds, None, FirmwareReadiness::NotRequired);
    candidate.target = LaunchTarget::Standalone {
        adapter_id: "mame",
        profile_id: "default".into(),
        profile_path: None,
    };
    candidate
}

/// Owner directive 2026-12-10: an arcade game whose catalogue is not set up
/// is never told its file "can't be found"; the finding names the catalogue
/// and offers the guided setup.
#[test]
fn arcade_findings_name_the_catalogue_not_a_missing_file() {
    let catalogue =
        super::diagnosis::findings_for(&mame_candidate(&[LaunchBlockerKind::ContentNotResolved]));
    assert_eq!(catalogue[0].title, "A MAME catalogue needs setting up");
    assert_eq!(
        catalogue[0].fix,
        Some(ReadinessAction::SetUpArcadeVerification)
    );
    let unverified = super::diagnosis::findings_for(&mame_candidate(&[
        LaunchBlockerKind::MameSetVerdictUnavailable,
    ]));
    assert_eq!(unverified[0].title, "This arcade game is not verified yet");
    let incomplete =
        super::diagnosis::findings_for(&mame_candidate(&[LaunchBlockerKind::MameSetIncomplete]));
    assert_eq!(incomplete[0].cause, Cause::ArcadeSetIncomplete);
    // Other emulators keep the file wording.
    let other = super::diagnosis::findings_for(&blocked(
        &[LaunchBlockerKind::ContentNotResolved],
        None,
        FirmwareReadiness::NotRequired,
    ));
    assert_eq!(other[0].cause, Cause::GameFileUnavailable);
}

/// The Browse & Play card of a real arcade game is spoken for by its
/// RetroArch arcade-core option as often as by standalone MAME; both name the
/// catalogue, never a missing file.
#[test]
fn an_arcade_retroarch_option_also_names_the_catalogue_not_a_missing_file() {
    use archivefs_core::emulator_environment::retroarch::{ProfileKind, ProfileRef, ProfileScope};
    let mut candidate = blocked(
        &[LaunchBlockerKind::ContentNotResolved],
        None,
        FirmwareReadiness::NotRequired,
    );
    candidate.target = LaunchTarget::RetroArchCore {
        profile: ProfileRef {
            profile_kind: ProfileKind::Native,
            scope: ProfileScope::User,
        },
        core_stem: "fbneo_libretro".into(),
        platform_id: "Arcade",
    };
    let findings = super::diagnosis::findings_for(&candidate);
    assert_eq!(findings[0].title, "A MAME catalogue needs setting up");
    assert_eq!(
        findings[0].fix,
        Some(ReadinessAction::SetUpArcadeVerification)
    );
}

#[test]
fn a_missing_arcade_file_is_said_first_and_briefly() {
    let said = mame_shortfall(
        "galaga: needs BIOS/device set namco51, namco54 which MAME could not find (missing: namco51/51xx.bin, namco54/54xx.bin). Your DAT catalogue identifies this set as complete, but the installed MAME cannot start it as it is",
    );
    assert_eq!(
        said,
        "Your MAME cannot find: namco51/51xx.bin, namco54/54xx.bin. Your DAT names the game correctly."
    );
    assert_eq!(
        mame_shortfall("gam: missing files: a.bin, b.bin; wrong dump version: c"),
        "Your MAME cannot find: a.bin, b.bin."
    );
    assert_eq!(mame_shortfall("another reason"), "another reason");
    assert_eq!(
        mame_shortfall("gam: missing files: a, b, c, d, e, f and 3 more"),
        "Your MAME cannot find: a, b, c and 6 more."
    );
}

#[test]
fn an_emulator_that_started_and_then_failed_is_not_reported_as_a_launch_failure() {
    let ran = "RPCS3 closed 3 second(s) after it started (exit status: 1). It last said: SPU: Unknown STOP code 0x3";
    assert_eq!(classify_start_failure(ran), StartFailure::EmulatorStopped);
    let attempt = Attempt::CouldNotStart {
        cause: classify_start_failure(ran),
        reason: ran.into(),
        technical: ran.into(),
    };
    assert_eq!(
        attempt.title(),
        "The emulator started, then stopped with an error."
    );
    assert!(attempt.hint().unwrap().contains("SPU STOP code"));
    assert_eq!(attempt.fix(), ReadinessAction::OpenActivity);
    assert!(!attempt.never_started());
    for refused in [
        "Atari800 was not started: not a disk",
        "Preflight(MissingFile)",
        "Os { kind: NotFound }",
    ] {
        assert_ne!(
            classify_start_failure(refused),
            StartFailure::EmulatorStopped,
            "{refused}"
        );
    }
}

#[test]
fn an_unmatched_problem_says_so_and_points_to_the_launch_log() {
    let summary = summary_for(&[LaunchBlockerKind::DolphinCandidateRequired]);
    assert_eq!(summary.findings[0].cause, Cause::Unrecognised);
    assert_eq!(summary.findings[0].fix, Some(ReadinessAction::OpenActivity));
    let text = text_of(&summary);
    assert!(text.contains("didn't recognise this problem"), "{text}");
    assert!(text.contains("launch log"), "{text}");
    // A genuine refusal keeps its own words.
    let refusal = summary_for(&[LaunchBlockerKind::CandidateBlocked]);
    assert_eq!(refusal.findings[0].cause, Cause::SafetyRefusal);
}

#[test]
fn a_zipped_game_whose_saves_would_be_lost_gets_its_own_words_not_the_generic_refusal() {
    let summary = summary_for(&[LaunchBlockerKind::RetroArchZippedSaveLocationUnsafe]);
    assert_eq!(
        summary.findings[0].title,
        "RetroArch would lose this zipped game's saves"
    );
    assert!(!text_of(&summary).contains("can't safely prepare this launch"));
    assert_eq!(
        summary.findings[0].fix,
        Some(ReadinessAction::RecheckReadiness)
    );
}

#[test]
fn a_chosen_copy_that_has_gone_says_so_and_offers_emulator_setup() {
    let mut candidates = vec![blocked(
        &[LaunchBlockerKind::ProfileIneligible],
        Some("/games/game.cue"),
        FirmwareReadiness::NotRequired,
    )];
    let found = [crate::emulator_setup::chosen_copy::Unusable {
        adapter_id: "duckstation",
        sentence: crate::emulator_setup::chosen_copy::sentence(
            "DuckStation",
            &archivefs_core::emulator_install_choice::ChosenCopyProblem::Gone,
            None,
        ),
        ..Default::default()
    }];
    crate::emulator_setup::chosen_copy::explain_candidates(&mut candidates, &found);
    let findings = super::diagnosis::findings_for(&candidates[0]);
    let finding = findings
        .iter()
        .find(|finding| finding.cause == Cause::EmulatorSetupIncomplete)
        .expect("the refusal is explained");
    assert_eq!(finding.title, "The emulator copy you chose can't be found");
    assert_eq!(
        finding.missing.as_deref(),
        Some(
            "The copy of DuckStation you chose can't be found. If it's on a drive that isn't connected, connect it and press Look again. Or press Fix DuckStation to pick another copy"
        )
    );
    assert_eq!(finding.fix, Some(ReadinessAction::SetUpEmulator));
}

/// An emulator that was not explained before (#1201 covered six): a gone
/// mGBA choice names the copy EmuWiz looked for and offers both ways out.
#[test]
fn a_gone_mgba_choice_names_the_copy_and_offers_choose_another_and_look_again() {
    let mut candidate = blocked(
        &[LaunchBlockerKind::ProfileIneligible],
        Some("/games/game.gba"),
        FirmwareReadiness::NotRequired,
    );
    candidate.target = LaunchTarget::Standalone {
        adapter_id: "mgba",
        profile_id: "mgba:chosen-copy-unusable".into(),
        profile_path: None,
    };
    let mut candidates = vec![candidate];
    // No mGBA folder offered, a gone choice: what readiness_input works out.
    let found = crate::emulator_setup::chosen_copy::unusable(
        &[],
        |id| {
            (id == "mGBA")
                .then_some(archivefs_core::emulator_install_choice::ChosenCopyProblem::Gone)
        },
        |id| (id == "mGBA").then(|| "/media/usb/emulators/mgba".to_owned()),
        |_| None,
    );
    assert_eq!(found.len(), 1, "{found:?}");
    crate::emulator_setup::chosen_copy::explain_candidates(&mut candidates, &found);
    let findings = super::diagnosis::findings_for(&candidates[0]);
    let finding = findings
        .iter()
        .find(|finding| finding.cause == Cause::EmulatorSetupIncomplete)
        .expect("the refusal is explained");
    assert_eq!(finding.title, "The emulator copy you chose can't be found");
    let named = finding.missing.as_deref().unwrap_or_default();
    assert!(
        named.starts_with("The copy of mGBA you chose can't be found")
            && named.contains("EmuWiz looked for /media/usb/emulators/mgba and it isn't there"),
        "{named}"
    );
    assert_eq!(
        finding.fixes(),
        vec![
            (ReadinessAction::SetUpEmulator, "Fix mGBA".to_owned()),
            (ReadinessAction::RecheckReadiness, "Look again".to_owned()),
        ]
    );
    // An unplugged drive offers both too; a copy that isn't ready only
    // offers another choice.
    for (problem, both) in [
        (
            archivefs_core::emulator_install_choice::ChosenCopyProblem::PlaceUnavailable {
                folder: "/media/usb".into(),
            },
            true,
        ),
        (
            archivefs_core::emulator_install_choice::ChosenCopyProblem::NotReady,
            false,
        ),
    ] {
        let mut candidates = vec![blocked(
            &[LaunchBlockerKind::ProfileIneligible],
            Some("/games/game.cue"),
            FirmwareReadiness::NotRequired,
        )];
        let found = [crate::emulator_setup::chosen_copy::Unusable {
            adapter_id: "duckstation",
            sentence: crate::emulator_setup::chosen_copy::sentence("DuckStation", &problem, None),
            ..Default::default()
        }];
        crate::emulator_setup::chosen_copy::explain_candidates(&mut candidates, &found);
        let findings = super::diagnosis::findings_for(&candidates[0]);
        let finding = findings
            .iter()
            .find(|finding| finding.cause == Cause::EmulatorSetupIncomplete)
            .expect("the refusal is explained");
        assert_eq!(
            finding.fixes().len(),
            if both { 2 } else { 1 },
            "{problem:?}"
        );
        assert_eq!(finding.fixes()[0].1, "Fix DuckStation");
    }
}

/// A chosen Flatpak that Play can't start yet (Flycast, mGBA, RMG, and
/// Amiberry's WHDLoad route): the card says so and offers ONE button, to the
/// one other installed copy. Only the decision and the action it produces
/// are tested; nothing is pressed, so no choice is saved.
#[test]
fn a_chosen_flatpak_that_cannot_start_offers_one_button_to_the_other_copy() {
    use archivefs_core::emulator_install_choice::ChosenCopyProblem;
    for (adapter, choice_id, display_name, other) in [
        ("flycast", "Flycast", "Flycast", "/usr/bin/flycast"),
        ("mgba", "mGBA", "mGBA", "/usr/bin/mgba-qt"),
        ("rmg", "RMG", "RMG", "/usr/bin/RMG"),
        ("amiberry", "Amiberry", "Amiberry", "/usr/bin/amiberry"),
    ] {
        let found = crate::emulator_setup::chosen_copy::unusable(
            &[],
            |id| (id == choice_id).then_some(ChosenCopyProblem::FlatpakNotStartable),
            |_| None,
            |id| (id == choice_id).then(|| PathBuf::from(other)),
        );
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].sentence.starts_with(&format!(
                "You chose the Flatpak version of {display_name}, which EmuWiz can't start yet."
            )),
            "{}",
            found[0].sentence
        );
        let mut candidate = blocked(
            &[LaunchBlockerKind::ProfileIneligible],
            Some("/games/game.bin"),
            FirmwareReadiness::NotRequired,
        );
        candidate.target = LaunchTarget::Standalone {
            adapter_id: adapter,
            profile_id: format!("{adapter}:chosen-copy-unusable"),
            profile_path: None,
        };
        let mut candidates = vec![candidate];
        crate::emulator_setup::chosen_copy::explain_candidates(&mut candidates, &found);
        let findings = super::diagnosis::findings_for(&candidates[0]);
        let finding = findings
            .iter()
            .find(|finding| finding.cause == Cause::EmulatorSetupIncomplete)
            .expect("the refusal is explained");
        let action = ReadinessAction::UseOtherCopy(choice_id);
        assert_eq!(finding.fix, Some(action), "{display_name}");
        assert_eq!(
            finding.fixes(),
            vec![(action, format!("Use {display_name} at {other} instead"))]
        );
        // Not a route: pressing it saves the choice in place, then checks again.
        assert_eq!(
            crate::gui_v2::native_workflows::route_for_action(action, 1),
            None
        );

        // No other copy installed: the one way out is Emulator Setup.
        let found = crate::emulator_setup::chosen_copy::unusable(
            &[],
            |id| (id == choice_id).then_some(ChosenCopyProblem::FlatpakNotStartable),
            |_| None,
            |_| None,
        );
        let mut candidates = vec![blocked(
            &[LaunchBlockerKind::ProfileIneligible],
            Some("/games/game.bin"),
            FirmwareReadiness::NotRequired,
        )];
        candidates[0].target = LaunchTarget::Standalone {
            adapter_id: adapter,
            profile_id: format!("{adapter}:chosen-copy-unusable"),
            profile_path: None,
        };
        crate::emulator_setup::chosen_copy::explain_candidates(&mut candidates, &found);
        let findings = super::diagnosis::findings_for(&candidates[0]);
        let finding = findings
            .iter()
            .find(|finding| finding.cause == Cause::EmulatorSetupIncomplete)
            .expect("the refusal is explained");
        assert_eq!(
            finding.fixes(),
            vec![(
                ReadinessAction::SetUpEmulator,
                format!("Fix {display_name}")
            )]
        );
    }
}

/// Every kind of blocker, by its full name. No catch-all arm: a new kind does not compile until
/// it is put in one of the two groups, so it can never silently become "unrecognised" again.
fn is_internal_refusal(kind: LaunchBlockerKind) -> bool {
    use LaunchBlockerKind::*;
    match kind {
        // A command plan was handed the wrong candidate, or a value the planner itself
        // fixes: nothing a person can act on.
        RetroArchCandidateRequired
        | DolphinCandidateRequired
        | Pcsx2CandidateRequired
        | DuckStationCandidateRequired
        | Rpcs3CandidateRequired
        | PpssppCandidateRequired
        | ScummVmCandidateRequired
        | FlycastCandidateRequired
        | MelonDsCandidateRequired
        | DesmumeCandidateRequired
        | MgbaCandidateRequired
        | MesenCandidateRequired
        | Snes9xCandidateRequired
        | Vita3kCandidateRequired
        | FsUaeCandidateRequired
        | XeniaCandidateRequired
        | XemuCandidateRequired
        | DosBoxCandidateRequired
        | AmiberryCandidateRequired
        | HatariCandidateRequired
        | XRoarCandidateRequired
        | RmgCandidateRequired
        | StellaCandidateRequired
        | OpenMsxCandidateRequired
        | TsugaruCandidateRequired
        | ViceCandidateRequired
        | HatariDiskDriveInvalid
        | HatariContentUnavailable => true,
        MediaTopologyBlocked
        | MediaTopologyReviewRequired
        | AzaharPlatformMismatch
        | AzaharContentFormatUnsupported
        | AzaharProfileUnavailable
        | CandidateBlocked
        | IdentityUnresolved
        | IdentityConflict
        | InspectionIncomplete
        | NoInstallationCandidate
        | ContentNotResolved
        | RequiredFirmwareMissing
        | ProfileIneligible
        | CoreMissing
        | AmbiguousCore
        | RetroArchProfileMissing
        | AmbiguousRetroArchProfile
        | RetroArchCoreMismatch
        | RetroArchExecutableMissing
        | AmbiguousRetroArchExecutable
        | RetroArchPathNotExact
        | RetroArchFlatpakVisibilityRefused
        | DolphinPlatformMismatch
        | DolphinGameIdMissing
        | DolphinContentFormatUnsupported
        | DolphinBindingUnavailable
        | Pcsx2PlatformMismatch
        | Pcsx2ContentFormatUnsupported
        | Pcsx2SerialMissing
        | Pcsx2BindingUnavailable
        | DuckStationPlatformMismatch
        | DuckStationContentFormatUnsupported
        | DuckStationSerialMissing
        | DuckStationBindingUnavailable
        | Rpcs3PlatformMismatch
        | Rpcs3ContentFormatUnsupported
        | Rpcs3TitleIdMissing
        | Rpcs3FirmwareUnavailable
        | Rpcs3BindingUnavailable
        | PpssppPlatformMismatch
        | PpssppContentFormatUnsupported
        | PpssppDiscIdMissing
        | PpssppBindingUnavailable
        | ScummVmPlatformMismatch
        | ScummVmContentUnsupported
        | ScummVmGameIdMissing
        | ScummVmBindingUnavailable
        | FlycastPlatformMismatch
        | FlycastContentFormatUnsupported
        | FlycastProductCodeMissing
        | FlycastBindingUnavailable
        | MelonDsPlatformMismatch
        | MelonDsContentFormatUnsupported
        | MelonDsGameKeyMissing
        | MelonDsBindingUnavailable
        | DesmumePlatformMismatch
        | DesmumeContentFormatUnsupported
        | DesmumeBindingUnavailable
        | MgbaPlatformMismatch
        | MgbaContentFormatUnsupported
        | MesenPlatformMismatch
        | MesenContentFormatUnsupported
        | MesenBindingUnavailable
        | MgbaBindingUnavailable
        | Snes9xPlatformMismatch
        | Snes9xContentFormatUnsupported
        | Snes9xBindingUnavailable
        | Vita3kPlatformMismatch
        | Vita3kContentUnsupported
        | Vita3kTitleIdMissing
        | Vita3kBindingUnavailable
        | Vita3kInstalledTitleMissing
        | Vita3kFirmwareUnavailable
        | Vita3kLicenseUnavailable
        | FsUaePlatformMismatch
        | FsUaeContentFormatUnsupported
        | FsUaeIdentityMissing
        | FsUaeProfileRequired
        | FsUaeBindingUnavailable
        | FsUaeKickstartUnavailable
        | FsUaeIpfBackendUnavailable
        | XeniaPlatformMismatch
        | XeniaContentFormatUnsupported
        | XeniaTitleIdMissing
        | XeniaBindingUnavailable
        | XemuPlatformMismatch
        | XemuContentFormatUnsupported
        | XemuTitleIdMissing
        | XemuBindingUnavailable
        | DosBoxPlatformMismatch
        | DosBoxContentUnsupported
        | DosBoxConfigMissing
        | DosBoxConfigMalformed
        | DosBoxConfigNoAutoexec
        | DosBoxBindingUnavailable
        | DosBoxVariantUnsupported
        | AmiberryPlatformMismatch
        | AmiberryBindingUnavailable
        | AmiberryProfileRequired
        | AmiberryContentFormatUnsupported
        | AmiberryMediaNotConfigured
        | AmiberryMachineAmbiguous
        | AmiberryKickstartUnavailable
        | AmiberryIpfBackendUnavailable
        | WhdloadTargetMissing
        | WhdloadSlaveMissing
        | WhdloadProfileAmbiguous
        | WhdloadTargetUnsupported
        | WhdloadSlaveNotBound
        | WhdloadExecutableMissing
        | WhdloadProfileMissing
        | WhdloadKickstartUnavailable
        | WhdloadHelperMissing
        | WhdloadTrainerOptionsRefused
        | MamePlatformMismatch
        | MameSetIdentityUnavailable
        | MameSetIdentityAmbiguous
        | MameSetIncomplete
        | MameSetUnknown
        | MameCheckDidNotFinish
        | MameCouldNotRun
        | MameSetFolderNotUsable
        | MameDependencyBlocked
        | MameSetVerdictUnavailable
        | MameEmulatorUnavailable
        | MameSearchPathUnconfigured
        | MameLaunchArrangementUnsupported
        | FbneoPlatformMismatch
        | FbneoIdentityUnavailable
        | FbneoIdentityAmbiguous
        | FbneoSetIncomplete
        | FbneoDependencyBlocked
        | FbneoCompatibilityUnavailable
        | FbneoEmulatorUnavailable
        | FbneoContentUnavailable
        | RetroArchArcadeSetNeedsArchive
        | RetroArchZippedSaveLocationUnsafe
        | HatariPlatformMismatch
        | HatariProfileUnavailable
        | HatariEmulatorUnavailable
        | HatariBindingAmbiguous
        | HatariMachineMismatch
        | HatariTosMissing
        | HatariTosUnavailable
        | HatariContentFormatUnsupported
        | HatariIpfBackendUnavailable
        | XRoarPlatformMismatch
        | XRoarContentFormatUnsupported
        | XRoarBindingUnavailable
        | XRoarFirmwareMissing
        | XRoarFirmwareUnavailable
        | CemuBindingUnavailable
        | CemuContentFormatUnsupported
        | CemuLayoutInvalid
        | CemuNotABaseTitle
        | CemuKeysRequired
        | CemuMlcUnavailable
        | CemuDriftBeforeSpawn
        | SameBoyPlatformMismatch
        | SameBoyRomHeaderInvalid
        | SameBoyIdentityConflict
        | SameBoyBindingUnavailable
        | SameBoyDriftBeforeSpawn
        | RmgPlatformMismatch
        | RmgContentFormatUnsupported
        | RmgBindingUnavailable
        | StellaPlatformMismatch
        | StellaContentFormatUnsupported
        | StellaBindingUnavailable
        | OpenMsxPlatformMismatch
        | OpenMsxContentFormatUnsupported
        | OpenMsxBindingUnavailable
        | TsugaruPlatformMismatch
        | TsugaruContentFormatUnsupported
        | TsugaruProfileUnavailable
        | TsugaruFirmwareMissing
        | TsugaruFirmwareUnavailable
        | VicePlatformMismatch
        | ViceContentFormatUnsupported
        | ViceBindingUnavailable => false,
    }
}

const ALL_BLOCKER_KINDS: &[LaunchBlockerKind] = &[
    LaunchBlockerKind::MediaTopologyBlocked,
    LaunchBlockerKind::MediaTopologyReviewRequired,
    LaunchBlockerKind::AzaharPlatformMismatch,
    LaunchBlockerKind::AzaharContentFormatUnsupported,
    LaunchBlockerKind::AzaharProfileUnavailable,
    LaunchBlockerKind::RetroArchCandidateRequired,
    LaunchBlockerKind::CandidateBlocked,
    LaunchBlockerKind::IdentityUnresolved,
    LaunchBlockerKind::IdentityConflict,
    LaunchBlockerKind::InspectionIncomplete,
    LaunchBlockerKind::NoInstallationCandidate,
    LaunchBlockerKind::ContentNotResolved,
    LaunchBlockerKind::RequiredFirmwareMissing,
    LaunchBlockerKind::ProfileIneligible,
    LaunchBlockerKind::CoreMissing,
    LaunchBlockerKind::AmbiguousCore,
    LaunchBlockerKind::RetroArchProfileMissing,
    LaunchBlockerKind::AmbiguousRetroArchProfile,
    LaunchBlockerKind::RetroArchCoreMismatch,
    LaunchBlockerKind::RetroArchExecutableMissing,
    LaunchBlockerKind::AmbiguousRetroArchExecutable,
    LaunchBlockerKind::RetroArchPathNotExact,
    LaunchBlockerKind::RetroArchFlatpakVisibilityRefused,
    LaunchBlockerKind::DolphinCandidateRequired,
    LaunchBlockerKind::DolphinPlatformMismatch,
    LaunchBlockerKind::DolphinGameIdMissing,
    LaunchBlockerKind::DolphinContentFormatUnsupported,
    LaunchBlockerKind::DolphinBindingUnavailable,
    LaunchBlockerKind::Pcsx2CandidateRequired,
    LaunchBlockerKind::Pcsx2PlatformMismatch,
    LaunchBlockerKind::Pcsx2ContentFormatUnsupported,
    LaunchBlockerKind::Pcsx2SerialMissing,
    LaunchBlockerKind::Pcsx2BindingUnavailable,
    LaunchBlockerKind::DuckStationCandidateRequired,
    LaunchBlockerKind::DuckStationPlatformMismatch,
    LaunchBlockerKind::DuckStationContentFormatUnsupported,
    LaunchBlockerKind::DuckStationSerialMissing,
    LaunchBlockerKind::DuckStationBindingUnavailable,
    LaunchBlockerKind::Rpcs3CandidateRequired,
    LaunchBlockerKind::Rpcs3PlatformMismatch,
    LaunchBlockerKind::Rpcs3ContentFormatUnsupported,
    LaunchBlockerKind::Rpcs3TitleIdMissing,
    LaunchBlockerKind::Rpcs3FirmwareUnavailable,
    LaunchBlockerKind::Rpcs3BindingUnavailable,
    LaunchBlockerKind::PpssppCandidateRequired,
    LaunchBlockerKind::PpssppPlatformMismatch,
    LaunchBlockerKind::PpssppContentFormatUnsupported,
    LaunchBlockerKind::PpssppDiscIdMissing,
    LaunchBlockerKind::PpssppBindingUnavailable,
    LaunchBlockerKind::ScummVmCandidateRequired,
    LaunchBlockerKind::ScummVmPlatformMismatch,
    LaunchBlockerKind::ScummVmContentUnsupported,
    LaunchBlockerKind::ScummVmGameIdMissing,
    LaunchBlockerKind::ScummVmBindingUnavailable,
    LaunchBlockerKind::FlycastCandidateRequired,
    LaunchBlockerKind::FlycastPlatformMismatch,
    LaunchBlockerKind::FlycastContentFormatUnsupported,
    LaunchBlockerKind::FlycastProductCodeMissing,
    LaunchBlockerKind::FlycastBindingUnavailable,
    LaunchBlockerKind::MelonDsCandidateRequired,
    LaunchBlockerKind::MelonDsPlatformMismatch,
    LaunchBlockerKind::MelonDsContentFormatUnsupported,
    LaunchBlockerKind::MelonDsGameKeyMissing,
    LaunchBlockerKind::MelonDsBindingUnavailable,
    LaunchBlockerKind::DesmumeCandidateRequired,
    LaunchBlockerKind::DesmumePlatformMismatch,
    LaunchBlockerKind::DesmumeContentFormatUnsupported,
    LaunchBlockerKind::DesmumeBindingUnavailable,
    LaunchBlockerKind::MgbaCandidateRequired,
    LaunchBlockerKind::MgbaPlatformMismatch,
    LaunchBlockerKind::MgbaContentFormatUnsupported,
    LaunchBlockerKind::MesenCandidateRequired,
    LaunchBlockerKind::MesenPlatformMismatch,
    LaunchBlockerKind::MesenContentFormatUnsupported,
    LaunchBlockerKind::MesenBindingUnavailable,
    LaunchBlockerKind::MgbaBindingUnavailable,
    LaunchBlockerKind::Snes9xCandidateRequired,
    LaunchBlockerKind::Snes9xPlatformMismatch,
    LaunchBlockerKind::Snes9xContentFormatUnsupported,
    LaunchBlockerKind::Snes9xBindingUnavailable,
    LaunchBlockerKind::Vita3kCandidateRequired,
    LaunchBlockerKind::Vita3kPlatformMismatch,
    LaunchBlockerKind::Vita3kContentUnsupported,
    LaunchBlockerKind::Vita3kTitleIdMissing,
    LaunchBlockerKind::Vita3kBindingUnavailable,
    LaunchBlockerKind::Vita3kInstalledTitleMissing,
    LaunchBlockerKind::Vita3kFirmwareUnavailable,
    LaunchBlockerKind::Vita3kLicenseUnavailable,
    LaunchBlockerKind::FsUaeCandidateRequired,
    LaunchBlockerKind::FsUaePlatformMismatch,
    LaunchBlockerKind::FsUaeContentFormatUnsupported,
    LaunchBlockerKind::FsUaeIdentityMissing,
    LaunchBlockerKind::FsUaeProfileRequired,
    LaunchBlockerKind::FsUaeBindingUnavailable,
    LaunchBlockerKind::FsUaeKickstartUnavailable,
    LaunchBlockerKind::FsUaeIpfBackendUnavailable,
    LaunchBlockerKind::XeniaCandidateRequired,
    LaunchBlockerKind::XeniaPlatformMismatch,
    LaunchBlockerKind::XeniaContentFormatUnsupported,
    LaunchBlockerKind::XeniaTitleIdMissing,
    LaunchBlockerKind::XeniaBindingUnavailable,
    LaunchBlockerKind::XemuCandidateRequired,
    LaunchBlockerKind::XemuPlatformMismatch,
    LaunchBlockerKind::XemuContentFormatUnsupported,
    LaunchBlockerKind::XemuTitleIdMissing,
    LaunchBlockerKind::XemuBindingUnavailable,
    LaunchBlockerKind::DosBoxCandidateRequired,
    LaunchBlockerKind::DosBoxPlatformMismatch,
    LaunchBlockerKind::DosBoxContentUnsupported,
    LaunchBlockerKind::DosBoxConfigMissing,
    LaunchBlockerKind::DosBoxConfigMalformed,
    LaunchBlockerKind::DosBoxConfigNoAutoexec,
    LaunchBlockerKind::DosBoxBindingUnavailable,
    LaunchBlockerKind::DosBoxVariantUnsupported,
    LaunchBlockerKind::AmiberryPlatformMismatch,
    LaunchBlockerKind::AmiberryCandidateRequired,
    LaunchBlockerKind::AmiberryBindingUnavailable,
    LaunchBlockerKind::AmiberryProfileRequired,
    LaunchBlockerKind::AmiberryContentFormatUnsupported,
    LaunchBlockerKind::AmiberryMediaNotConfigured,
    LaunchBlockerKind::AmiberryMachineAmbiguous,
    LaunchBlockerKind::AmiberryKickstartUnavailable,
    LaunchBlockerKind::AmiberryIpfBackendUnavailable,
    LaunchBlockerKind::WhdloadTargetMissing,
    LaunchBlockerKind::WhdloadSlaveMissing,
    LaunchBlockerKind::WhdloadProfileAmbiguous,
    LaunchBlockerKind::WhdloadTargetUnsupported,
    LaunchBlockerKind::WhdloadSlaveNotBound,
    LaunchBlockerKind::WhdloadExecutableMissing,
    LaunchBlockerKind::WhdloadProfileMissing,
    LaunchBlockerKind::WhdloadKickstartUnavailable,
    LaunchBlockerKind::WhdloadHelperMissing,
    LaunchBlockerKind::WhdloadTrainerOptionsRefused,
    LaunchBlockerKind::MamePlatformMismatch,
    LaunchBlockerKind::MameSetIdentityUnavailable,
    LaunchBlockerKind::MameSetIdentityAmbiguous,
    LaunchBlockerKind::MameSetIncomplete,
    LaunchBlockerKind::MameSetUnknown,
    LaunchBlockerKind::MameCheckDidNotFinish,
    LaunchBlockerKind::MameCouldNotRun,
    LaunchBlockerKind::MameSetFolderNotUsable,
    LaunchBlockerKind::MameDependencyBlocked,
    LaunchBlockerKind::MameSetVerdictUnavailable,
    LaunchBlockerKind::MameEmulatorUnavailable,
    LaunchBlockerKind::MameSearchPathUnconfigured,
    LaunchBlockerKind::MameLaunchArrangementUnsupported,
    LaunchBlockerKind::FbneoPlatformMismatch,
    LaunchBlockerKind::FbneoIdentityUnavailable,
    LaunchBlockerKind::FbneoIdentityAmbiguous,
    LaunchBlockerKind::FbneoSetIncomplete,
    LaunchBlockerKind::FbneoDependencyBlocked,
    LaunchBlockerKind::FbneoCompatibilityUnavailable,
    LaunchBlockerKind::FbneoEmulatorUnavailable,
    LaunchBlockerKind::FbneoContentUnavailable,
    LaunchBlockerKind::RetroArchArcadeSetNeedsArchive,
    LaunchBlockerKind::RetroArchZippedSaveLocationUnsafe,
    LaunchBlockerKind::HatariCandidateRequired,
    LaunchBlockerKind::HatariPlatformMismatch,
    LaunchBlockerKind::HatariProfileUnavailable,
    LaunchBlockerKind::HatariEmulatorUnavailable,
    LaunchBlockerKind::HatariBindingAmbiguous,
    LaunchBlockerKind::HatariMachineMismatch,
    LaunchBlockerKind::HatariTosMissing,
    LaunchBlockerKind::HatariTosUnavailable,
    LaunchBlockerKind::HatariContentFormatUnsupported,
    LaunchBlockerKind::HatariIpfBackendUnavailable,
    LaunchBlockerKind::HatariDiskDriveInvalid,
    LaunchBlockerKind::HatariContentUnavailable,
    LaunchBlockerKind::XRoarCandidateRequired,
    LaunchBlockerKind::XRoarPlatformMismatch,
    LaunchBlockerKind::XRoarContentFormatUnsupported,
    LaunchBlockerKind::XRoarBindingUnavailable,
    LaunchBlockerKind::XRoarFirmwareMissing,
    LaunchBlockerKind::XRoarFirmwareUnavailable,
    LaunchBlockerKind::CemuBindingUnavailable,
    LaunchBlockerKind::CemuContentFormatUnsupported,
    LaunchBlockerKind::CemuLayoutInvalid,
    LaunchBlockerKind::CemuNotABaseTitle,
    LaunchBlockerKind::CemuKeysRequired,
    LaunchBlockerKind::CemuMlcUnavailable,
    LaunchBlockerKind::CemuDriftBeforeSpawn,
    LaunchBlockerKind::SameBoyPlatformMismatch,
    LaunchBlockerKind::SameBoyRomHeaderInvalid,
    LaunchBlockerKind::SameBoyIdentityConflict,
    LaunchBlockerKind::SameBoyBindingUnavailable,
    LaunchBlockerKind::SameBoyDriftBeforeSpawn,
    LaunchBlockerKind::RmgCandidateRequired,
    LaunchBlockerKind::RmgPlatformMismatch,
    LaunchBlockerKind::RmgContentFormatUnsupported,
    LaunchBlockerKind::RmgBindingUnavailable,
    LaunchBlockerKind::StellaCandidateRequired,
    LaunchBlockerKind::StellaPlatformMismatch,
    LaunchBlockerKind::StellaContentFormatUnsupported,
    LaunchBlockerKind::StellaBindingUnavailable,
    LaunchBlockerKind::OpenMsxCandidateRequired,
    LaunchBlockerKind::OpenMsxPlatformMismatch,
    LaunchBlockerKind::OpenMsxContentFormatUnsupported,
    LaunchBlockerKind::OpenMsxBindingUnavailable,
    LaunchBlockerKind::TsugaruCandidateRequired,
    LaunchBlockerKind::TsugaruPlatformMismatch,
    LaunchBlockerKind::TsugaruContentFormatUnsupported,
    LaunchBlockerKind::TsugaruProfileUnavailable,
    LaunchBlockerKind::TsugaruFirmwareMissing,
    LaunchBlockerKind::TsugaruFirmwareUnavailable,
    LaunchBlockerKind::ViceCandidateRequired,
    LaunchBlockerKind::VicePlatformMismatch,
    LaunchBlockerKind::ViceContentFormatUnsupported,
    LaunchBlockerKind::ViceBindingUnavailable,
];

#[test]
fn every_kind_of_blocker_has_words_except_the_internal_ones() {
    for &kind in ALL_BLOCKER_KINDS {
        let summary = summary_for(&[kind]);
        if is_internal_refusal(kind) {
            continue;
        }
        let Some(finding) = summary.findings.first() else {
            continue;
        };
        assert_ne!(finding.cause, Cause::Unrecognised, "{kind:?}");
        assert_ne!(
            finding.title, "EmuWiz didn't recognise this problem",
            "{kind:?}"
        );
    }
}

#[test]
fn each_emulator_specific_blocker_leads_to_a_button_that_puts_it_right_or_to_none() {
    const CASES: &[(LaunchBlockerKind, Option<ReadinessAction>)] = &[
        (
            LaunchBlockerKind::MameEmulatorUnavailable,
            Some(ReadinessAction::SetUpEmulator),
        ),
        (
            LaunchBlockerKind::FbneoEmulatorUnavailable,
            Some(ReadinessAction::SetUpEmulator),
        ),
        (
            LaunchBlockerKind::HatariEmulatorUnavailable,
            Some(ReadinessAction::SetUpEmulator),
        ),
        (
            LaunchBlockerKind::HatariBindingAmbiguous,
            Some(ReadinessAction::SetUpEmulator),
        ),
        (
            LaunchBlockerKind::HatariIpfBackendUnavailable,
            Some(ReadinessAction::SetUpEmulator),
        ),
        (
            LaunchBlockerKind::AmiberryMediaNotConfigured,
            Some(ReadinessAction::SetUpEmulator),
        ),
        (
            LaunchBlockerKind::HatariTosMissing,
            Some(ReadinessAction::CheckFirmware),
        ),
        (
            LaunchBlockerKind::HatariTosUnavailable,
            Some(ReadinessAction::CheckFirmware),
        ),
        (
            LaunchBlockerKind::FbneoIdentityUnavailable,
            Some(ReadinessAction::ReviewProblem),
        ),
        (
            LaunchBlockerKind::ScummVmContentUnsupported,
            Some(ReadinessAction::ReviewProblem),
        ),
        (
            LaunchBlockerKind::Vita3kContentUnsupported,
            Some(ReadinessAction::ReviewProblem),
        ),
        (
            LaunchBlockerKind::DosBoxContentUnsupported,
            Some(ReadinessAction::ReviewProblem),
        ),
        (
            LaunchBlockerKind::CemuLayoutInvalid,
            Some(ReadinessAction::ReviewProblem),
        ),
        (
            LaunchBlockerKind::CemuNotABaseTitle,
            Some(ReadinessAction::ReviewProblem),
        ),
        (
            LaunchBlockerKind::SameBoyRomHeaderInvalid,
            Some(ReadinessAction::ReviewProblem),
        ),
        (
            LaunchBlockerKind::MameLaunchArrangementUnsupported,
            Some(ReadinessAction::ReviewProblem),
        ),
        (
            LaunchBlockerKind::FbneoIdentityAmbiguous,
            Some(ReadinessAction::SetUpArcadeVerification),
        ),
        (
            LaunchBlockerKind::FbneoSetIncomplete,
            Some(ReadinessAction::CheckGamesFolder),
        ),
        (
            LaunchBlockerKind::FbneoContentUnavailable,
            Some(ReadinessAction::CheckGamesFolder),
        ),
        (
            LaunchBlockerKind::FlycastProductCodeMissing,
            Some(ReadinessAction::ReviewIdentity),
        ),
        (
            LaunchBlockerKind::MelonDsGameKeyMissing,
            Some(ReadinessAction::ReviewIdentity),
        ),
        (
            LaunchBlockerKind::SameBoyIdentityConflict,
            Some(ReadinessAction::ReviewIdentity),
        ),
        (
            LaunchBlockerKind::CemuDriftBeforeSpawn,
            Some(ReadinessAction::RecheckReadiness),
        ),
        (
            LaunchBlockerKind::SameBoyDriftBeforeSpawn,
            Some(ReadinessAction::RecheckReadiness),
        ),
        (LaunchBlockerKind::RetroArchArcadeSetNeedsArchive, None),
        (LaunchBlockerKind::DosBoxConfigMissing, None),
        (LaunchBlockerKind::DosBoxConfigMalformed, None),
        (LaunchBlockerKind::DosBoxConfigNoAutoexec, None),
        (LaunchBlockerKind::DosBoxVariantUnsupported, None),
        (LaunchBlockerKind::AmiberryMachineAmbiguous, None),
        (LaunchBlockerKind::HatariMachineMismatch, None),
        (LaunchBlockerKind::MameSearchPathUnconfigured, None),
        (LaunchBlockerKind::FbneoCompatibilityUnavailable, None),
        (LaunchBlockerKind::Vita3kInstalledTitleMissing, None),
        (LaunchBlockerKind::Vita3kLicenseUnavailable, None),
        (LaunchBlockerKind::CemuMlcUnavailable, None),
    ];
    for &(kind, button) in CASES {
        let summary = summary_for(&[kind]);
        assert_eq!(summary.findings[0].fix, button, "{kind:?}");
        assert!(!is_internal_refusal(kind), "{kind:?}");
    }
    // The list names every kind that gained words here, and each only once.
    let mut seen: Vec<_> = CASES.iter().map(|(kind, _)| format!("{kind:?}")).collect();
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), CASES.len());
}

#[test]
fn two_blockers_of_one_cause_with_different_sentences_are_two_points_the_program_first() {
    // Settings missing and the program missing are both "emulator setup".
    let both = summary_for(&[
        LaunchBlockerKind::DosBoxConfigMissing,
        LaunchBlockerKind::MameEmulatorUnavailable,
    ]);
    assert_eq!(both.findings.len(), 2, "{:?}", both.findings);
    assert_eq!(
        both.findings[0].title,
        "The emulator's program is missing or not chosen"
    );
    assert_eq!(
        both.findings[1].title,
        "This DOS game has no DOSBox settings EmuWiz can use"
    );
    // The same sentence for two blockers stays one point, with both lines under it.
    let same = summary_for(&[
        LaunchBlockerKind::DosBoxConfigMissing,
        LaunchBlockerKind::DosBoxConfigMalformed,
    ]);
    assert_eq!(same.findings.len(), 1, "{:?}", same.findings);
    assert_eq!(same.findings[0].technical.len(), 2);
}

#[test]
fn a_whdload_refusal_with_its_own_sentence_says_it_instead_of_a_safety_check() {
    for kind in [
        LaunchBlockerKind::WhdloadTargetMissing,
        LaunchBlockerKind::WhdloadSlaveMissing,
        LaunchBlockerKind::WhdloadProfileAmbiguous,
        LaunchBlockerKind::WhdloadTargetUnsupported,
        LaunchBlockerKind::WhdloadSlaveNotBound,
    ] {
        let summary = blocked_on("fsuae", &[kind]);
        assert_eq!(summary.findings.len(), 1, "{kind:?}");
        assert_eq!(
            summary.findings[0].title, "EmuWiz will not start this Amiga game as it is",
            "{kind:?}"
        );
        let text = text_of(&summary);
        assert!(
            !text.contains("can't safely prepare this launch"),
            "{kind:?}"
        );
        assert!(text.contains("technical detail for"), "{kind:?}: {text}");
    }
}

#[cfg(unix)]
#[test]
fn a_start_that_ended_with_an_error_shows_its_sentence_and_keeps_the_program_text_technical() {
    let text = crate::launch_readiness_page::ended_words::failure_text(
        "mGBA",
        &archivefs_core::launch::process_spawn::ProcessExitReport {
            status: Ok(std::os::unix::process::ExitStatusExt::from_raw(256)),
            stderr: b"bad frobnicator 7 in a made-up place\n".to_vec(),
        },
    )
    .unwrap();
    let failure = LaunchFailure::new(None, text);
    assert_eq!(failure.reason, "mGBA started, then stopped with an error.");
    assert!(failure.technical.contains("bad frobnicator 7"));
    assert_eq!(
        classify_start_failure(&failure.technical),
        StartFailure::EmulatorStopped
    );
}

#[test]
fn a_start_that_failed_shows_its_sentence_and_keeps_the_rendered_error_technical() {
    let message = "Dolphin failed to launch.";
    let technical = crate::launch_readiness_page::ended_words::with_detail(
        message,
        "Spawn(Spawn(Os { code: 2, kind: NotFound, message: \"No such file\" }))",
    );
    let failure = LaunchFailure::new(Some(message), technical);
    assert_eq!(failure.reason, message);
    assert!(failure.technical.contains("Os { code: 2"));
    assert_eq!(
        classify_start_failure(&failure.technical),
        StartFailure::ProgramMissing
    );
}
