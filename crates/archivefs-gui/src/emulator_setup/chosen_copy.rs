//! When the installation the player chose for an emulator cannot be used,
//! Play refuses instead of starting a different copy (which may keep other
//! saves and settings), says why in one plain sentence, and starts nothing
//! else by itself until the player chooses.

use archivefs_core::emulator_install_choice::ChosenCopyProblem;
use archivefs_core::launch::{
    FirmwareReadiness, LaunchBlockerKind, LaunchCandidate, LaunchPlan, LaunchTarget,
    StandaloneProfileInput,
};

/// The emulators whose finders honour a saved Flatpak or program choice,
/// with their display names.
const CHOOSABLE: [(&str, &str); 6] = [
    ("pcsx2", "PCSX2"),
    ("duckstation", "DuckStation"),
    ("ppsspp", "PPSSPP"),
    ("rpcs3", "RPCS3"),
    ("melonds", "melonDS"),
    ("cemu", "Cemu"),
];

/// One emulator whose chosen copy explains why Play has nothing to start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Unusable {
    pub(crate) adapter_id: &'static str,
    pub(crate) sentence: String,
}

/// The sentence shown wherever Play's refusal is shown.
#[must_use]
pub(crate) fn sentence(display_name: &str, problem: &ChosenCopyProblem) -> String {
    match problem {
        ChosenCopyProblem::Gone => format!(
            "The copy of {display_name} you chose can't be found. Open Emulator Setup to choose again."
        ),
        ChosenCopyProblem::NotReady => format!(
            "The copy of {display_name} you chose isn't ready to play yet (a copy that has never been opened has no settings folder). Open it once on its own, or open Emulator Setup to choose another copy."
        ),
        ChosenCopyProblem::PlaceUnavailable { folder } => format!(
            "The copy of {display_name} you chose is in {}, which isn't available. Connect that drive, or open Emulator Setup to choose another copy.",
            folder.display()
        ),
        ChosenCopyProblem::ChoicesUnreadable { kept_copy } => {
            archivefs_core::emulator_install_choice::choices_unreadable_sentence(
                display_name,
                kept_copy,
            )
        }
    }
}

/// Whether a blocker's text is one of these refusals.
#[must_use]
pub(crate) fn is_refusal(detail: &str) -> bool {
    detail.starts_with("The copy of ") && detail.contains(" you chose ")
}

/// Whether such a refusal is about a drive or folder that isn't available
/// (the choice is kept), rather than a copy that has gone.
#[must_use]
pub(crate) fn is_place_unavailable(detail: &str) -> bool {
    is_refusal(detail) && detail.contains(", which isn't available.")
}

/// Whether such a refusal is about a chosen copy that is there but cannot
/// be started yet.
#[must_use]
pub(crate) fn is_not_ready(detail: &str) -> bool {
    is_refusal(detail) && detail.contains(" you chose isn't ready to play yet")
}

/// The emulators, among those offered in `profiles`, for which Play has no
/// usable settings folder because of the chosen copy. Worked out from this
/// search's own answer, never from an earlier one. `problem` is
/// `emulator_install_choice::chosen_copy_problem`.
#[must_use]
pub(crate) fn unusable(
    profiles: &[StandaloneProfileInput],
    problem: impl Fn(&str) -> Option<ChosenCopyProblem>,
) -> Vec<Unusable> {
    CHOOSABLE
        .iter()
        .filter(|(adapter_id, _)| {
            !profiles
                .iter()
                .any(|profile| profile.adapter_id == *adapter_id && profile.eligible)
        })
        .filter_map(|(adapter_id, display_name)| {
            problem(adapter_id).map(|problem| Unusable {
                adapter_id,
                sentence: sentence(display_name, &problem),
            })
        })
        .collect()
}

/// Adds one ineligible entry for such an emulator when no settings folder
/// of it is offered at all, so the card names the reason instead of "no
/// emulator found".
pub(crate) fn add_missing_entries(profiles: &mut Vec<StandaloneProfileInput>, found: &[Unusable]) {
    for entry in found {
        if !profiles.iter().any(|p| p.adapter_id == entry.adapter_id) {
            profiles.push(StandaloneProfileInput {
                adapter_id: entry.adapter_id,
                profile_id: format!("{}:chosen-copy-unusable", entry.adapter_id),
                profile_path: None,
                eligible: false,
                firmware: FirmwareReadiness::NotRequired,
            });
        }
    }
}

/// Gives that emulator's "not eligible" refusals the reason and, when it is
/// a route for this game, holds every other option until the player
/// chooses (a RetroArch core never becomes automatic in its place).
pub(crate) fn explain(plan: &mut LaunchPlan, found: &[Unusable]) {
    if let Some(sentence) = explain_candidates(&mut plan.candidates, found) {
        archivefs_core::launch::launch_choice::hold_for_new_choice(plan, &sentence);
    }
}

/// [`explain`] for the candidates alone; returns the sentence used when one
/// of them was explained.
pub(crate) fn explain_candidates(
    candidates: &mut [LaunchCandidate],
    found: &[Unusable],
) -> Option<String> {
    let mut used = None;
    for candidate in candidates {
        let LaunchTarget::Standalone { adapter_id, .. } = &candidate.target else {
            continue;
        };
        let Some(entry) = found.iter().find(|entry| entry.adapter_id == *adapter_id) else {
            continue;
        };
        for blocker in &mut candidate.blockers {
            if blocker.kind == LaunchBlockerKind::ProfileIneligible {
                blocker.detail.clone_from(&entry.sentence);
                used = Some(entry.sentence.clone());
            }
        }
    }
    used
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(adapter_id: &'static str, eligible: bool) -> StandaloneProfileInput {
        StandaloneProfileInput {
            adapter_id,
            profile_id: format!("{adapter_id}:x"),
            profile_path: None,
            eligible,
            firmware: FirmwareReadiness::NotRequired,
        }
    }

    #[test]
    fn only_an_emulator_with_nothing_usable_is_explained_and_an_entry_added_once() {
        let mut profiles = vec![input("ppsspp", false), input("rpcs3", true)];
        let gone = |_: &str| Some(ChosenCopyProblem::Gone);
        let found = unusable(&profiles, gone);
        // RPCS3 has a usable folder, so its choice explains nothing.
        assert!(found.iter().all(|entry| entry.adapter_id != "rpcs3"));
        add_missing_entries(&mut profiles, &found);
        assert_eq!(
            profiles.iter().filter(|p| p.adapter_id == "ppsspp").count(),
            1
        );
        assert!(
            profiles
                .iter()
                .any(|p| p.adapter_id == "pcsx2" && !p.eligible)
        );
        assert!(unusable(&profiles, |_| None).is_empty());
    }

    #[test]
    fn an_unplugged_drive_is_not_called_gone() {
        let gone = sentence("PCSX2", &ChosenCopyProblem::Gone);
        assert_eq!(
            gone,
            "The copy of PCSX2 you chose can't be found. Open Emulator Setup to choose again."
        );
        let away = sentence(
            "PCSX2",
            &ChosenCopyProblem::PlaceUnavailable {
                folder: "/media/usb/emulators".into(),
            },
        );
        assert!(away.contains("/media/usb/emulators, which isn't available"));
        assert!(!away.contains("can't be found"));
        assert!(is_refusal(&gone) && is_refusal(&away));
        assert!(is_place_unavailable(&away) && !is_place_unavailable(&gone));
        let unopened = sentence("PCSX2", &ChosenCopyProblem::NotReady);
        assert!(is_refusal(&unopened) && is_not_ready(&unopened));
        assert!(!is_not_ready(&gone) && !unopened.contains("can't be found"));
    }

    #[test]
    fn a_retroarch_core_is_held_when_the_chosen_copy_cannot_be_used() {
        use archivefs_core::emulator_environment::retroarch::{
            ProfileKind, ProfileRef, ProfileScope,
        };
        use archivefs_core::launch::{
            CandidatePreference, LaunchBlocker, LaunchContentRef, LaunchPlanSummary,
            LaunchReadiness, LaunchWarningKind,
        };
        let content = LaunchContentRef {
            kind: None,
            container: None,
            resolved_path: Some("/games/game.iso".into()),
            requires_mount: false,
            provenance: "synthetic".into(),
        };
        let blocked = LaunchCandidate {
            target: LaunchTarget::Standalone {
                adapter_id: "pcsx2",
                profile_id: "pcsx2:chosen-copy-unusable".into(),
                profile_path: None,
            },
            content: content.clone(),
            firmware: FirmwareReadiness::NotRequired,
            blockers: vec![LaunchBlocker::new(
                LaunchBlockerKind::ProfileIneligible,
                "the discovered profile is not eligible",
            )],
            warnings: vec![],
            readiness: LaunchReadiness::Blocked,
            preference: CandidatePreference::Undetermined,
        };
        let core = LaunchCandidate {
            target: LaunchTarget::RetroArchCore {
                profile: ProfileRef {
                    profile_kind: ProfileKind::Native,
                    scope: ProfileScope::User,
                },
                core_stem: "pcsx2_libretro".into(),
                platform_id: "PS2",
            },
            content,
            firmware: FirmwareReadiness::NotRequired,
            blockers: vec![],
            warnings: vec![],
            readiness: LaunchReadiness::Ready,
            preference: CandidatePreference::SoleEligible,
        };
        let mut plan = LaunchPlan {
            platform_id: Some("PS2".into()),
            game_key: Some("fixture".into()),
            candidates: vec![blocked, core],
            summary: LaunchPlanSummary {
                candidates: 2,
                ready: 1,
                ready_with_warnings: 0,
                blocked: 1,
            },
            media_topology: None,
        };
        let found = [Unusable {
            adapter_id: "pcsx2",
            sentence: sentence("PCSX2", &ChosenCopyProblem::Gone),
        }];
        explain(&mut plan, &found);
        let core = &plan.candidates[1];
        assert_eq!(core.preference, CandidatePreference::Undetermined);
        assert!(
            core.warnings
                .iter()
                .any(|warning| warning.kind == LaunchWarningKind::PreferredLaunchChoiceUnavailable)
        );
        assert_eq!(plan.candidates[0].blockers[0].detail, found[0].sentence);
    }
}
