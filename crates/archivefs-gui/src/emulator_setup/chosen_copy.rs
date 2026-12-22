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
const CHOOSABLE: [(&str, &str); 5] = [
    ("pcsx2", "PCSX2"),
    ("duckstation", "DuckStation"),
    ("ppsspp", "PPSSPP"),
    ("rpcs3", "RPCS3"),
    ("melonds", "melonDS"),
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
        ChosenCopyProblem::PlaceUnavailable { folder } => format!(
            "The copy of {display_name} you chose is in {}, which isn't available. Connect that drive, or open Emulator Setup to choose another copy.",
            folder.display()
        ),
    }
}

/// Whether a blocker's text is one of these refusals.
#[must_use]
pub(crate) fn is_refusal(detail: &str) -> bool {
    detail.starts_with("The copy of ") && detail.contains(" you chose ")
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
    }
}
