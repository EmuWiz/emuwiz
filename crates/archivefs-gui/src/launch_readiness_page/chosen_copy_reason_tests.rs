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
    gamer_blocker_for_plan(plan, true, true)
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
    let shown = most_specific_blocked(&plan).expect("a blocked copy");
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
