//! When the installation the player chose for an emulator can no longer be
//! found, Play refuses instead of starting a different copy (which may keep
//! other saves and settings), and says so in one plain sentence.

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

/// The sentence shown wherever Play's refusal is shown.
#[must_use]
pub(crate) fn sentence(display_name: &str) -> String {
    format!(
        "The copy of {display_name} you chose can't be found. Open Emulator Setup to choose again."
    )
}

/// Whether a blocker's text is this refusal.
#[must_use]
pub(crate) fn is_refusal(detail: &str) -> bool {
    CHOOSABLE
        .iter()
        .any(|(_, display_name)| detail == sentence(display_name))
}

/// Adds one ineligible entry for an emulator whose chosen copy has gone and
/// which has no settings folder offered at all, so the card names the reason
/// instead of "no emulator found". `missing` is
/// `emulator_install_choice::chosen_installation_missing`.
pub(crate) fn add_missing_entries(
    profiles: &mut Vec<StandaloneProfileInput>,
    missing: impl Fn(&str) -> bool,
) {
    for (adapter_id, _) in CHOOSABLE {
        if missing(adapter_id) && !profiles.iter().any(|p| p.adapter_id == adapter_id) {
            profiles.push(StandaloneProfileInput {
                adapter_id,
                profile_id: format!("{adapter_id}:chosen-copy-missing"),
                profile_path: None,
                eligible: false,
                firmware: FirmwareReadiness::NotRequired,
            });
        }
    }
}

/// Gives each of that emulator's "not eligible" refusals the reason.
pub(crate) fn explain(plan: &mut LaunchPlan, missing: impl Fn(&str) -> bool) {
    explain_candidates(&mut plan.candidates, missing);
}

pub(crate) fn explain_candidates(
    candidates: &mut [LaunchCandidate],
    missing: impl Fn(&str) -> bool,
) {
    for candidate in candidates {
        let LaunchTarget::Standalone { adapter_id, .. } = &candidate.target else {
            continue;
        };
        let Some((_, display_name)) = CHOOSABLE.iter().find(|(id, _)| id == adapter_id) else {
            continue;
        };
        if !missing(adapter_id) {
            continue;
        }
        for blocker in &mut candidate.blockers {
            if blocker.kind == LaunchBlockerKind::ProfileIneligible {
                blocker.detail = sentence(display_name);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_gone_choice_gets_an_entry_only_when_nothing_else_is_offered() {
        let mut profiles = vec![StandaloneProfileInput {
            adapter_id: "ppsspp",
            profile_id: "ppsspp:native".into(),
            profile_path: None,
            eligible: false,
            firmware: FirmwareReadiness::NotRequired,
        }];
        add_missing_entries(&mut profiles, |id| id == "ppsspp" || id == "pcsx2");
        let ids: Vec<&str> = profiles.iter().map(|p| p.profile_id.as_str()).collect();
        assert_eq!(ids, ["ppsspp:native", "pcsx2:chosen-copy-missing"]);
        assert!(profiles.iter().all(|p| !p.eligible));
        assert!(is_refusal(&sentence("PCSX2")));
        assert_eq!(
            sentence("PCSX2"),
            "The copy of PCSX2 you chose can't be found. Open Emulator Setup to choose again."
        );
    }
}
