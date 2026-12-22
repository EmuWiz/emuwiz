//! When the installation the player chose for an emulator cannot be used,
//! Play refuses instead of starting a different copy (which may keep other
//! saves and settings), says why in one plain sentence, and starts nothing
//! else by itself until the player chooses.

use std::path::PathBuf;

use archivefs_core::emulator_install_choice::ChosenCopyProblem;
use archivefs_core::launch::{
    FirmwareReadiness, LaunchBlockerKind, LaunchCandidate, LaunchPlan, LaunchTarget,
    StandaloneProfileInput,
};

/// How an emulator's finders follow the saved choice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rule {
    /// `prefer_chosen_installation`: a program or a Flatpak.
    Installation,
    /// `prefer_chosen`: a program only
    /// (`emulator_install_choice::PROGRAM_CHOICE_EMULATORS`).
    Program,
}

/// One emulator whose finders keep only the chosen copy, so a chosen copy
/// that cannot be used leaves Play nothing to start for it.
#[derive(Clone, Copy, Debug)]
struct Choosable {
    /// The launch adapter's id.
    adapter_id: &'static str,
    /// The id the choice is saved under (and the finder asks with).
    choice_id: &'static str,
    display_name: &'static str,
    rule: Rule,
}

const fn choosable(
    adapter_id: &'static str,
    choice_id: &'static str,
    display_name: &'static str,
    rule: Rule,
) -> Choosable {
    Choosable {
        adapter_id,
        choice_id,
        display_name,
        rule,
    }
}

/// Every emulator whose finders honour a saved choice: Play refuses for each
/// of them, and this page explains each refusal the same way.
const CHOOSABLE: &[Choosable] = &[
    choosable("pcsx2", "PCSX2", "PCSX2", Rule::Installation),
    choosable(
        "duckstation",
        "DuckStation",
        "DuckStation",
        Rule::Installation,
    ),
    choosable("ppsspp", "PPSSPP", "PPSSPP", Rule::Installation),
    choosable("rpcs3", "RPCS3", "RPCS3", Rule::Installation),
    choosable("melonds", "melonDS", "melonDS", Rule::Installation),
    choosable("cemu", "Cemu", "Cemu", Rule::Installation),
    choosable("amiberry", "Amiberry", "Amiberry", Rule::Program),
    choosable("desmume", "DeSmuME", "DeSmuME", Rule::Program),
    choosable("fsuae", "FS-UAE", "FS-UAE", Rule::Program),
    choosable("flycast", "Flycast", "Flycast", Rule::Program),
    choosable("hatari", "Hatari", "Hatari", Rule::Program),
    choosable("mesen", "Mesen", "Mesen", Rule::Program),
    choosable("mgba", "mGBA", "mGBA", Rule::Program),
    choosable("openmsx", "openMSX", "openMSX", Rule::Program),
    choosable("rmg", "RMG", "RMG", Rule::Program),
    choosable("sameboy", "SameBoy", "SameBoy", Rule::Program),
    choosable("snes9x", "Snes9x", "Snes9x", Rule::Program),
    choosable("stella", "Stella", "Stella", Rule::Program),
    choosable("vice", "VICE", "VICE", Rule::Program),
    choosable("vita3k", "Vita3K", "Vita3K", Rule::Program),
];

/// One emulator whose chosen copy explains why Play has nothing to start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Unusable {
    pub(crate) adapter_id: &'static str,
    pub(crate) sentence: String,
}

/// The chosen copy of `choice_id`, as the player would recognise it: the
/// program's path, or the Flatpak's id. Reads the saved choices, so it is
/// never called from a test.
#[must_use]
pub(crate) fn chosen_copy_named(choice_id: &str) -> Option<String> {
    use archivefs_core::emulator_install_choice::Choice;
    Some(
        match archivefs_core::emulator_install_choice::get(choice_id)? {
            Choice::Path { path } => path.display().to_string(),
            Choice::Flatpak { app_id } => format!("the Flatpak {app_id}"),
        },
    )
}

/// The one other installed copy "Use … instead" offers when the chosen
/// Flatpak can't be started yet; `None` when there is none or more than one
/// (the player then chooses in Emulator Setup). Reads the real
/// installations, so it is never called from a test.
#[must_use]
pub(crate) fn other_copy(choice_id: &str) -> Option<PathBuf> {
    match archivefs_core::emulator_install_choice::other_programs(choice_id).as_slice() {
        [one] => Some(one.clone()),
        _ => None,
    }
}

/// How the refusal of a chosen Flatpak that can't be started yet begins.
const FLATPAK_NOT_STARTABLE: &str = "You chose the Flatpak version of ";
const CANT_START_YET: &str = ", which EmuWiz can't start yet.";
const OTHER_COPY_AT: &str = " Your other copy is at ";

/// The sentence shown wherever Play's refusal is shown. `chosen` names the
/// chosen copy (its path, or its Flatpak) when it is known; for a chosen
/// Flatpak that can't be started yet it is the other installed copy.
#[must_use]
pub(crate) fn sentence(
    display_name: &str,
    problem: &ChosenCopyProblem,
    chosen: Option<&str>,
) -> String {
    match problem {
        ChosenCopyProblem::FlatpakNotStartable => match chosen {
            Some(other) => format!(
                "{FLATPAK_NOT_STARTABLE}{display_name}{CANT_START_YET}{OTHER_COPY_AT}{other}."
            ),
            None => format!(
                "{FLATPAK_NOT_STARTABLE}{display_name}{CANT_START_YET} Open Emulator Setup to choose another copy."
            ),
        },
        ChosenCopyProblem::Gone => match chosen {
            Some(chosen) => format!(
                "The copy of {display_name} you chose can't be found: EmuWiz looked for {chosen} and it isn't there. If it's on a drive that isn't connected, connect it and press Look again. Or press Choose another to pick another copy."
            ),
            None => format!(
                "The copy of {display_name} you chose can't be found. If it's on a drive that isn't connected, connect it and press Look again. Or press Choose another to pick another copy."
            ),
        },
        ChosenCopyProblem::NotReady => format!(
            "The copy of {display_name} you chose isn't ready to play yet (a copy that has never been opened has no settings folder). Open it once on its own, or open Emulator Setup to choose another copy."
        ),
        ChosenCopyProblem::PlaceUnavailable { folder } => format!(
            "The copy of {display_name} you chose is in {}, which isn't available. Connect that drive and press Look again, or press Choose another to pick another copy.",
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
    (detail.starts_with("The copy of ") && detail.contains(" you chose "))
        || flatpak_not_startable(detail).is_some()
}

/// For the refusal of a chosen Flatpak that can't be started yet: the id
/// the emulator's choice is saved under and, when there is one other
/// installed copy, the label of the one button that switches to it
/// ("Use mGBA at /usr/bin/mgba-qt instead").
#[must_use]
pub(crate) fn flatpak_not_startable(detail: &str) -> Option<(&'static str, Option<String>)> {
    let rest = detail.strip_prefix(FLATPAK_NOT_STARTABLE)?;
    let (display_name, after) = rest.split_once(CANT_START_YET)?;
    let entry = CHOOSABLE
        .iter()
        .find(|entry| entry.display_name == display_name)?;
    let label = after
        .strip_prefix(OTHER_COPY_AT)
        .map(|other| other.strip_suffix('.').unwrap_or(other))
        .filter(|other| !other.is_empty())
        .map(|other| format!("Use {display_name} at {other} instead"));
    Some((entry.choice_id, label))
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
/// `emulator_install_choice::chosen_copy_problem`, `chosen` is
/// [`chosen_copy_named`] and `other` is [`other_copy`]; all take the id the
/// choice is saved under. `other` is asked only for a chosen Flatpak that
/// can't be started yet.
#[must_use]
pub(crate) fn unusable(
    profiles: &[StandaloneProfileInput],
    problem: impl Fn(&str) -> Option<ChosenCopyProblem>,
    chosen: impl Fn(&str) -> Option<String>,
    other: impl Fn(&str) -> Option<PathBuf>,
) -> Vec<Unusable> {
    CHOOSABLE
        .iter()
        .filter(|entry| {
            !profiles
                .iter()
                .any(|profile| profile.adapter_id == entry.adapter_id && profile.eligible)
        })
        .filter_map(|entry| {
            let problem = problem(entry.choice_id)?;
            // A program that is there but not offered is only "not ready"
            // when this search looked for that emulator at all; some are
            // looked for only for certain games (WHDLoad, for example).
            if entry.rule == Rule::Program
                && problem == ChosenCopyProblem::NotReady
                && !profiles
                    .iter()
                    .any(|profile| profile.adapter_id == entry.adapter_id)
            {
                return None;
            }
            let named = if problem == ChosenCopyProblem::FlatpakNotStartable {
                other(entry.choice_id).map(|path| path.display().to_string())
            } else {
                chosen(entry.choice_id)
            };
            Some(Unusable {
                adapter_id: entry.adapter_id,
                sentence: sentence(entry.display_name, &problem, named.as_deref()),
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
        let found = unusable(&profiles, gone, |_| None, |_| None);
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
        assert!(unusable(&profiles, |_| None, |_| None, |_| None).is_empty());
    }

    #[test]
    fn an_unplugged_drive_is_not_called_gone() {
        let gone = sentence(
            "PCSX2",
            &ChosenCopyProblem::Gone,
            Some("/opt/pcsx2/pcsx2-qt"),
        );
        assert_eq!(
            gone,
            "The copy of PCSX2 you chose can't be found: EmuWiz looked for /opt/pcsx2/pcsx2-qt and it isn't there. If it's on a drive that isn't connected, connect it and press Look again. Or press Choose another to pick another copy."
        );
        let away = sentence(
            "PCSX2",
            &ChosenCopyProblem::PlaceUnavailable {
                folder: "/media/usb/emulators".into(),
            },
            None,
        );
        assert!(away.contains("/media/usb/emulators, which isn't available"));
        assert!(!away.contains("can't be found"));
        assert!(is_refusal(&gone) && is_refusal(&away));
        assert!(is_place_unavailable(&away) && !is_place_unavailable(&gone));
        let unopened = sentence("PCSX2", &ChosenCopyProblem::NotReady, None);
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
            sentence: sentence("PCSX2", &ChosenCopyProblem::Gone, None),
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
    /// Every emulator whose finder keeps only the chosen program (the core
    /// list) is explained here too, under the id its choice is saved with.
    #[test]
    fn every_program_choice_emulator_is_explained() {
        let mut ours: Vec<&str> = CHOOSABLE
            .iter()
            .filter(|entry| entry.rule == Rule::Program)
            .map(|entry| entry.choice_id)
            .collect();
        let mut core = archivefs_core::emulator_install_choice::PROGRAM_CHOICE_EMULATORS.to_vec();
        core.sort_unstable();
        ours.sort_unstable();
        assert_eq!(ours, core);
        // A gone choice of each, with nothing of it offered, is explained
        // and names the copy that was looked for.
        let found = unusable(
            &[],
            |_| Some(ChosenCopyProblem::Gone),
            |id| Some(format!("/gone/{id}")),
            |_| None,
        );
        for entry in CHOOSABLE {
            let explained = found
                .iter()
                .find(|unusable| unusable.adapter_id == entry.adapter_id)
                .unwrap_or_else(|| panic!("{} is not explained", entry.display_name));
            assert!(
                explained
                    .sentence
                    .contains(&format!("looked for /gone/{}", entry.choice_id)),
                "{}",
                explained.sentence
            );
            assert!(is_refusal(&explained.sentence));
        }
    }

    /// A program that is there is "not ready" only where this search looked
    /// for that emulator; elsewhere (a WHDLoad-only route, say) it says
    /// nothing, so a working choice never holds another route.
    #[test]
    fn a_program_choice_is_not_called_unready_where_it_was_not_looked_for() {
        let unready = |_: &str| Some(ChosenCopyProblem::NotReady);
        let found = unusable(&[], unready, |_| None, |_| None);
        assert!(found.iter().all(|entry| entry.adapter_id != "fsuae"));
        assert!(found.iter().any(|entry| entry.adapter_id == "pcsx2"));
        let found = unusable(&[input("fsuae", false)], unready, |_| None, |_| None);
        assert!(found.iter().any(|entry| entry.adapter_id == "fsuae"));
    }
}
