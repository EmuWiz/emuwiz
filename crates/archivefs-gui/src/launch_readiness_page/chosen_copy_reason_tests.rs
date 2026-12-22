//! The reason Play is withheld belongs to the copy the player chose, never to
//! another copy of the same emulator that was not chosen.

use super::*;
use archivefs_core::launch::{
    CandidatePreference, FirmwareReadiness, LaunchBlocker, LaunchBlockerKind, LaunchContentRef,
    LaunchPlanSummary, LaunchWarning, LaunchWarningKind,
};

fn copy(
    profile: &str,
    preference: CandidatePreference,
    firmware: FirmwareReadiness,
    blockers: Vec<LaunchBlocker>,
) -> LaunchCandidate {
    let warnings = if firmware == FirmwareReadiness::PresentUnverified {
        vec![LaunchWarning::new(
            LaunchWarningKind::FirmwarePresentUnverified,
            "required firmware is present but its contents were not verified",
        )]
    } else {
        Vec::new()
    };
    LaunchCandidate {
        target: LaunchTarget::Standalone {
            adapter_id: "pcsx2",
            profile_id: profile.into(),
            profile_path: None,
        },
        content: LaunchContentRef {
            kind: None,
            container: Some(LaunchContainerKind::PlainFile),
            resolved_path: Some("/games/fixture.iso".into()),
            requires_mount: false,
            provenance: "test".into(),
        },
        firmware,
        readiness: if !blockers.is_empty() {
            LaunchReadiness::Blocked
        } else if warnings.is_empty() {
            LaunchReadiness::Ready
        } else {
            LaunchReadiness::ReadyWithWarnings
        },
        blockers,
        warnings,
        preference,
    }
}

fn plan(candidates: Vec<LaunchCandidate>) -> LaunchPlan {
    LaunchPlan {
        platform_id: Some("PS2".into()),
        game_key: Some("fixture".into()),
        candidates,
        summary: LaunchPlanSummary::default(),
        media_topology: None,
    }
}

fn not_eligible() -> Vec<LaunchBlocker> {
    vec![LaunchBlocker::new(
        LaunchBlockerKind::ProfileIneligible,
        "the discovered profile is not eligible",
    )]
}

fn blocker_of(plan: &LaunchPlan) -> GamerBlocker {
    gamer_blocker_for_plan_with(plan, true, true, None)
}

#[test]
fn an_unverified_bios_on_the_chosen_copy_is_the_reason_not_the_other_copys() {
    // The other copy is listed first and cannot be bound.
    let plan = plan(vec![
        copy(
            "flatpak",
            CandidatePreference::Undetermined,
            FirmwareReadiness::Verified,
            not_eligible(),
        ),
        copy(
            "native",
            CandidatePreference::Remembered,
            FirmwareReadiness::PresentUnverified,
            Vec::new(),
        ),
    ]);
    let blocker = blocker_of(&plan);
    assert_eq!(blocker.kind, GamerBlockerKind::EmulatorSetupIncomplete);
    assert_eq!(blocker.emulator.as_deref(), Some("PCSX2"));
    assert_eq!(blocker.detail, PS2_BIOS_UNCONFIRMED);
    assert!(!blocker.detail.contains("not eligible"));
}

#[test]
fn the_chosen_copys_own_blocker_wins_over_an_unchosen_copy_listed_first() {
    let plan = plan(vec![
        copy(
            "flatpak",
            CandidatePreference::Undetermined,
            FirmwareReadiness::Verified,
            not_eligible(),
        ),
        copy(
            "native",
            CandidatePreference::Remembered,
            FirmwareReadiness::Missing,
            vec![LaunchBlocker::new(
                LaunchBlockerKind::RequiredFirmwareMissing,
                "required firmware/BIOS is missing",
            )],
        ),
    ]);
    let blocker = blocker_of(&plan);
    assert_eq!(blocker.detail, "required firmware/BIOS is missing");
}

#[test]
fn a_specific_reason_beats_the_planners_generic_one_on_the_same_copy() {
    let plan = plan(vec![copy(
        "native",
        CandidatePreference::SoleEligible,
        FirmwareReadiness::Missing,
        vec![
            LaunchBlocker::new(
                LaunchBlockerKind::ProfileIneligible,
                "the discovered profile is not eligible",
            ),
            LaunchBlocker::new(
                LaunchBlockerKind::RequiredFirmwareMissing,
                "required firmware/BIOS is missing",
            ),
        ],
    )]);
    assert_eq!(
        blocker_of(&plan).detail,
        "required firmware/BIOS is missing"
    );
}

#[test]
fn with_no_choice_the_first_blocked_copy_still_speaks() {
    let plan = plan(vec![copy(
        "native",
        CandidatePreference::Undetermined,
        FirmwareReadiness::Verified,
        not_eligible(),
    )]);
    assert_eq!(
        blocker_of(&plan).detail,
        "the discovered profile is not eligible"
    );
}

#[test]
fn the_card_shows_the_copy_with_the_real_reason_and_its_own_firmware() {
    // The unchosen copy has its BIOS and only the generic refusal; the chosen
    // one lacks its BIOS. The card must show the second, not "firmware ready".
    let plan = plan(vec![
        copy(
            "native",
            CandidatePreference::Undetermined,
            FirmwareReadiness::Verified,
            not_eligible(),
        ),
        copy(
            "flatpak",
            CandidatePreference::Undetermined,
            FirmwareReadiness::Missing,
            vec![LaunchBlocker::new(
                LaunchBlockerKind::RequiredFirmwareMissing,
                "required firmware/BIOS is missing",
            )],
        ),
    ]);
    let shown = most_specific_blocked(&plan, None).expect("a blocked copy");
    assert_eq!(
        shown.target,
        LaunchTarget::Standalone {
            adapter_id: "pcsx2",
            profile_id: "flatpak".into(),
            profile_path: None,
        }
    );
    assert_eq!(shown.firmware, FirmwareReadiness::Missing);
}

fn with_choice(
    plan: &LaunchPlan,
    choice: &archivefs_core::emulator_install_choice::Choice,
) -> GamerBlocker {
    gamer_blocker_for_plan_with(plan, true, true, Some(choice))
}

fn flatpak_choice() -> archivefs_core::emulator_install_choice::Choice {
    archivefs_core::emulator_install_choice::Choice::Flatpak {
        app_id: "net.pcsx2.PCSX2".into(),
    }
}

fn program_choice() -> archivefs_core::emulator_install_choice::Choice {
    archivefs_core::emulator_install_choice::Choice::Path {
        path: "/apps/PCSX2.AppImage".into(),
    }
}

fn specific(detail: &str) -> Vec<LaunchBlocker> {
    vec![LaunchBlocker::new(
        LaunchBlockerKind::RequiredFirmwareMissing,
        detail,
    )]
}

#[test]
fn a_saved_flatpak_with_only_the_general_reason_is_not_given_the_appimages_reason() {
    // Plan: the AppImage has a specific reason, the chosen Flatpak only the
    // general one. The Flatpak is the answer, by name.
    let plan = plan(vec![
        copy(
            "pcsx2-native-1",
            CandidatePreference::Undetermined,
            FirmwareReadiness::Missing,
            specific("required firmware/BIOS is missing"),
        ),
        copy(
            "pcsx2-flatpak-user-1",
            CandidatePreference::Undetermined,
            FirmwareReadiness::Verified,
            not_eligible(),
        ),
    ]);
    let blocker = with_choice(&plan, &flatpak_choice());
    assert_eq!(blocker.emulator.as_deref(), Some("PCSX2"));
    assert!(
        blocker.detail.contains("PCSX2 (Flatpak)"),
        "{}",
        blocker.detail
    );
    assert!(blocker.detail.contains("can't use"), "{}", blocker.detail);
    assert!(
        !blocker.detail.contains("BIOS is missing"),
        "{}",
        blocker.detail
    );
    let shown = most_specific_blocked(&plan, Some(&flatpak_choice())).unwrap();
    assert!(
        matches!(&shown.target, LaunchTarget::Standalone { profile_id, .. } if profile_id.starts_with("pcsx2-flatpak"))
    );
}

#[test]
fn a_saved_program_with_only_the_general_reason_is_not_given_the_flatpaks_reason() {
    let plan = plan(vec![
        copy(
            "pcsx2-flatpak-user-1",
            CandidatePreference::Undetermined,
            FirmwareReadiness::Missing,
            specific("required firmware/BIOS is missing"),
        ),
        copy(
            "pcsx2-native-1",
            CandidatePreference::Undetermined,
            FirmwareReadiness::Verified,
            not_eligible(),
        ),
    ]);
    let blocker = with_choice(&plan, &program_choice());
    assert!(
        blocker.detail.contains("PCSX2 (PCSX2.AppImage)"),
        "{}",
        blocker.detail
    );
    assert!(blocker.detail.contains("can't use"), "{}", blocker.detail);
    assert!(
        !blocker.detail.contains("BIOS is missing"),
        "{}",
        blocker.detail
    );
}

#[test]
fn the_chosen_copys_own_specific_reason_is_shown_with_its_name() {
    let plan = plan(vec![
        copy(
            "pcsx2-native-1",
            CandidatePreference::Undetermined,
            FirmwareReadiness::Verified,
            not_eligible(),
        ),
        copy(
            "pcsx2-flatpak-user-1",
            CandidatePreference::Undetermined,
            FirmwareReadiness::Missing,
            specific("required firmware/BIOS is missing"),
        ),
    ]);
    let blocker = with_choice(&plan, &flatpak_choice());
    assert_eq!(
        blocker.detail,
        "PCSX2 (Flatpak): required firmware/BIOS is missing"
    );
}

#[test]
fn a_saved_choice_that_no_longer_exists_says_so_and_borrows_no_reason() {
    // The choice is a Flatpak, but only a program is in the plan.
    let plan = plan(vec![copy(
        "pcsx2-native-1",
        CandidatePreference::Undetermined,
        FirmwareReadiness::Missing,
        specific("required firmware/BIOS is missing"),
    )]);
    let blocker = with_choice(&plan, &flatpak_choice());
    assert!(
        blocker.detail.contains("PCSX2 (Flatpak)"),
        "{}",
        blocker.detail
    );
    assert!(
        blocker.detail.contains("can't be found"),
        "{}",
        blocker.detail
    );
    assert!(
        !blocker.detail.contains("BIOS is missing"),
        "{}",
        blocker.detail
    );
}

use crate::emulator_setup::chosen_copy;
use archivefs_core::emulator_environment::retroarch::RetroArchEnvironmentReport;
use archivefs_core::emulator_install_choice::ChosenCopyProblem;
use archivefs_core::launch::{
    CanonicalIdentityStatus, LaunchContentKind, ResolvedIdentity, StandaloneProfileInput,
    build_launch_plan,
};

/// The plan the app builds: ineligible PCSX2 profiles (all of them stopped by
/// the chosen copy), Emulator Setup's own entry and sentence from the real
/// `unusable`/`add_missing_entries`/`explain`.
fn real_plan(
    profile_ids: &[&str],
    problem: ChosenCopyProblem,
    chosen: Option<&str>,
) -> (LaunchPlan, Vec<chosen_copy::Unusable>) {
    let mut profiles: Vec<StandaloneProfileInput> = profile_ids
        .iter()
        .map(|id| StandaloneProfileInput {
            adapter_id: "pcsx2",
            profile_id: (*id).into(),
            profile_path: None,
            eligible: false,
            firmware: FirmwareReadiness::Verified,
        })
        .collect();
    let found = chosen_copy::unusable(
        &profiles,
        |id| (id == "pcsx2").then(|| problem.clone()),
        |_| chosen.map(str::to_owned),
        |_| Vec::new(),
    );
    chosen_copy::add_missing_entries(&mut profiles, &found);
    let mut plan = build_launch_plan(
        &CanonicalIdentityStatus::Resolved(ResolvedIdentity {
            platform_id: "PS2".into(),
            game_key: "fixture".into(),
        }),
        &LaunchContentRef {
            kind: Some(LaunchContentKind::OpticalDisc),
            container: Some(LaunchContainerKind::PlainFile),
            resolved_path: Some("/games/fixture.iso".into()),
            requires_mount: false,
            provenance: "test".into(),
        },
        &profiles,
        &RetroArchEnvironmentReport {
            format_version: 1,
            profiles: Vec::new(),
            diagnostics: Vec::new(),
        },
        &[],
    );
    chosen_copy::explain(&mut plan, &found, |_| true);
    (plan, found)
}

#[test]
fn while_the_search_is_running_a_missing_chosen_copy_is_not_decided() {
    let (plan, _) = real_plan(
        &[],
        ChosenCopyProblem::Gone,
        Some("the Flatpak net.pcsx2.PCSX2"),
    );
    let blocker = gamer_blocker_for_plan_with(&plan, true, false, Some(&flatpak_choice()));
    assert_eq!(blocker.kind, GamerBlockerKind::EmulatorNotChecked);
}

#[test]
fn a_gone_flatpak_shows_the_plans_own_sentence_unchanged() {
    let (plan, found) = real_plan(
        &[],
        ChosenCopyProblem::Gone,
        Some("the Flatpak net.pcsx2.PCSX2"),
    );
    let blocker = with_choice(&plan, &flatpak_choice());
    assert_eq!(blocker.detail, found[0].sentence);
    assert!(!blocker.detail.starts_with("PCSX2 ("), "{}", blocker.detail);
}

#[test]
fn a_deleted_program_beside_another_program_profile_shows_the_plans_sentence() {
    let (plan, found) = real_plan(
        &["pcsx2-native-1"],
        ChosenCopyProblem::Gone,
        Some("/apps/PCSX2.AppImage"),
    );
    let blocker = with_choice(&plan, &program_choice());
    assert_eq!(blocker.detail, found[0].sentence);
}

#[test]
fn a_drive_that_is_away_shows_the_plans_sentence_not_gone() {
    let (plan, found) = real_plan(
        &["pcsx2-native-1"],
        ChosenCopyProblem::PlaceUnavailable {
            folder: "/mnt/apps".into(),
        },
        Some("/mnt/apps/PCSX2.AppImage"),
    );
    let blocker = with_choice(&plan, &program_choice());
    assert_eq!(blocker.detail, found[0].sentence);
    assert!(
        !blocker.detail.contains("can't be found any more"),
        "{}",
        blocker.detail
    );
}

#[test]
fn another_copys_sentence_never_appears_for_the_chosen_one() {
    // Two profiles, both stopped by the chosen copy: one sentence, the plan's.
    let (plan, found) = real_plan(
        &["pcsx2-native-1", "pcsx2-flatpak-user-1"],
        ChosenCopyProblem::NotReady,
        Some("/apps/PCSX2.AppImage"),
    );
    let blocker = with_choice(&plan, &program_choice());
    assert_eq!(blocker.detail, found[0].sentence);
}

#[test]
fn a_saved_choice_with_neither_an_entry_nor_a_profile_never_says_gone() {
    // A usable native profile only; the saved choice is a Flatpak with no
    // settings folder yet (so no candidate), and the plan has no entry.
    let plan = plan(vec![copy(
        "pcsx2-native-1",
        CandidatePreference::SoleEligible,
        FirmwareReadiness::Verified,
        Vec::new(),
    )]);
    let blocker = with_choice(&plan, &flatpak_choice());
    assert!(
        blocker.detail.contains("can't use PCSX2 (Flatpak) yet"),
        "{}",
        blocker.detail
    );
    assert!(
        !blocker.detail.contains("can't be found"),
        "{}",
        blocker.detail
    );
}

#[test]
fn a_chosen_copys_reason_that_is_not_a_setup_problem_keeps_its_kind() {
    let plan = plan(vec![copy(
        "pcsx2-flatpak-user-1",
        CandidatePreference::Undetermined,
        FirmwareReadiness::Verified,
        vec![LaunchBlocker::new(
            LaunchBlockerKind::FsUaeIpfBackendUnavailable,
            "the IPF reader is not installed",
        )],
    )]);
    let blocker = with_choice(&plan, &flatpak_choice());
    assert_eq!(blocker.kind, GamerBlockerKind::LaunchPlanInvalid);
    assert!(blocker.detail.contains("the IPF reader is not installed"));
}
