//! Keeps RetroArch cheats with the RetroArch and core Play starts the game
//! in. Play's own plan decides which that is
//! ([`crate::gui_v2::launch_readiness_summary::selected_candidate`]) and
//! [`installation_for_play`] says where it is now; this only compares. It
//! never switches anything: a difference is a refusal that says so.

use std::path::Path;

use archivefs_core::launch::play_installation::{PlayInstallation, installation_for_play};
use archivefs_core::launch::{LaunchCandidate, LaunchTarget};
use archivefs_core::patch_manager::RetroArchCheatSetupDiscovery;

use super::add_to_retroarch::Target;
use crate::*;

/// What Play settled on for a game, as far as cheats are concerned. Four
/// different answers, because each needs a different thing done: wait, ask the
/// person, or say it is another emulator.
#[derive(Debug, Clone, Default)]
pub(crate) enum PlayPick {
    /// Play's plan for this game has not been read yet (or RetroArch has not
    /// been looked at). Nothing is known: wait, and write nothing.
    #[default]
    NotChecked,
    /// Play's plan is there, but no single way of starting the game stands
    /// out (two copies or cores that fit equally well).
    Tie,
    /// A finished answer: Play cannot start this game yet (the game is not
    /// identified, a BIOS or setup is missing, its file could not be read).
    /// Not a wait: it says why, and where the game's own Play page is.
    CannotStart(String),
    /// Play starts the game in an emulator other than RetroArch.
    OtherEmulator,
    /// Play starts the game in this RetroArch copy and core.
    RetroArch(Box<LaunchCandidate>),
}

/// The same pick when it says the same: a changed warning on the plan is not
/// another pick.
impl PartialEq for PlayPick {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::NotChecked, Self::NotChecked)
            | (Self::Tie, Self::Tie)
            | (Self::OtherEmulator, Self::OtherEmulator) => true,
            (Self::CannotStart(a), Self::CannotStart(b)) => a == b,
            (Self::RetroArch(a), Self::RetroArch(b)) => a.target == b.target,
            _ => false,
        }
    }
}
impl Eq for PlayPick {}

const NOT_CHECKED: &str = "EmuWiz has not finished checking which RetroArch and core Play starts \
     this game in, so nothing was changed. Wait a moment, then try again.";
const TIE: &str = "EmuWiz cannot tell which RetroArch and core Play starts for this game, so \
     nothing was changed. Open Emulators or this game's Play page, choose one, then try again.";
const CANNOT_START: &str = "Play cannot start this game yet";
const OTHER_EMULATOR: &str = "Play starts this game in another emulator, not RetroArch, so these \
     cheats would do nothing. Nothing was changed.";

impl PlayPick {
    /// What Play's plan settled on: the candidate it would start (`None`: no
    /// single one stands out).
    pub(crate) fn of(candidate: Option<&LaunchCandidate>) -> Self {
        match candidate {
            None => Self::Tie,
            Some(c) if matches!(c.target, LaunchTarget::RetroArchCore { .. }) => {
                Self::RetroArch(Box::new(c.clone()))
            }
            Some(_) => Self::OtherEmulator,
        }
    }

    /// A finished answer that Play cannot start the game yet, with the reason.
    pub(crate) fn cannot_start(reason: &str) -> Self {
        Self::CannotStart(format!(
            "{reason} Open this game's Play page to put that right."
        ))
    }

    /// The pick a launch input stands for; `None` while it says nothing yet
    /// (the game's evidence or RetroArch's scan is still loading). Answers
    /// that are finished, even when they are "no", are never `None`.
    pub(crate) fn from_input(input: &launch_readiness_page::LaunchReadinessInput) -> Option<Self> {
        use launch_readiness_page::LaunchReadinessInput as Input;
        match input {
            Input::EvidenceNotLoaded | Input::RetroArchNotScanned => None,
            Input::Plan {
                retroarch_scanned: false,
                ..
            } => None,
            Input::Plan { plan, .. } => {
                let usable = plan.candidates.iter().any(|candidate| {
                    candidate.readiness != archivefs_core::launch::LaunchReadiness::Blocked
                        && candidate.blockers.is_empty()
                });
                if !usable {
                    return Some(Self::cannot_start(
                        "Every way of starting this game is blocked (for example a BIOS or \
                         a core is missing).",
                    ));
                }
                Some(Self::of(
                    crate::gui_v2::launch_readiness_summary::selected_candidate(plan),
                ))
            }
            Input::IdentityUnknown(_)
            | Input::IdentityConflicting
            | Input::DiscFilesUnresolved(_)
            | Input::InspectionIncomplete => Some(Self::cannot_start(
                "EmuWiz has not been able to identify this game or read its file.",
            )),
            // Other emulators' own snapshots: never a RetroArch core.
            _ => Some(Self::OtherEmulator),
        }
    }

    pub(crate) fn core(&self) -> Option<&str> {
        let Self::RetroArch(candidate) = self else {
            return None;
        };
        match &candidate.target {
            LaunchTarget::RetroArchCore { core_stem, .. } => Some(core_stem),
            LaunchTarget::Standalone { .. } => None,
        }
    }

    /// The picked copy among the usable profiles of the cheats page.
    pub(crate) fn profile_id(&self, discovery: &RetroArchCheatSetupDiscovery) -> Option<String> {
        let Self::RetroArch(candidate) = self else {
            return None;
        };
        let LaunchTarget::RetroArchCore { profile, .. } = &candidate.target else {
            return None;
        };
        discovery
            .profiles
            .iter()
            .find(|p| {
                p.eligible
                    && (p.installation_type, p.scope) == (profile.profile_kind, profile.scope)
            })
            .map(|p| p.profile_id.clone())
    }
}

/// Refuses `target` unless Play uses that RetroArch and core now. Reads the
/// saved choice and the folders again, so call it from a worker. Every answer
/// but "this RetroArch and core" is a refusal that says what to do.
// Tests pass their own answer: this one reads the person's own folders.
#[cfg_attr(test, allow(dead_code))]
pub(crate) fn plays_here(target: &Target) -> Result<(), String> {
    match &target.plays {
        PlayPick::RetroArch(candidate) => same_as_play(target, &installation_for_play(candidate)),
        PlayPick::NotChecked => Err(NOT_CHECKED.into()),
        PlayPick::CannotStart(why) => Err(format!("{CANNOT_START}: {why} Nothing was changed.")),
        PlayPick::Tie => Err(TIE.into()),
        PlayPick::OtherEmulator => Err(OTHER_EMULATOR.into()),
    }
}

fn same_as_play(target: &Target, play: &PlayInstallation) -> Result<(), String> {
    let facts = match play {
        PlayInstallation::Exact(facts) => facts,
        PlayInstallation::Gone { what: why, .. } => {
            return Err(format!(
                "Play cannot start this game in RetroArch now ({why}), so nothing was changed. \
                 Put that right first, then try again."
            ));
        }
        PlayInstallation::Ambiguous { reason: why, .. } => {
            return Err(format!(
                "EmuWiz cannot tell which RetroArch Play starts for this game ({why}), so \
                 nothing was changed. Open Emulators, choose RetroArch, pick the one you use, \
                 then try again."
            ));
        }
        PlayInstallation::NotYetShared { .. } => {
            return Err(
                "EmuWiz cannot tell which RetroArch Play starts for this game. \
                        Nothing was changed."
                    .into(),
            );
        }
    };
    let name = &facts.display_name;
    if target.settings_folder.as_deref() != Some(facts.settings_folder.as_path()) {
        return Err(format!(
            "Play starts this game in {name}, which is not the RetroArch chosen here, so these \
             cheats would do nothing. Nothing was changed. Choose the one Play uses here, or \
             change which one Play uses under Emulators."
        ));
    }
    if target.request.retroarch_core != facts.core || target.core_file != facts.core_library {
        return Err(format!(
            "Play starts this game in {name} with the core {}, not {}, so these cheats would do \
             nothing. Nothing was changed. Choose the core Play uses here, or change the core \
             under Play.",
            facts.core.as_deref().unwrap_or("it chooses itself"),
            target
                .request
                .retroarch_core
                .as_deref()
                .unwrap_or("the one chosen here"),
        ));
    }
    Ok(())
}

impl ArchiveFsApp {
    /// Play's last known pick for `archive`.
    pub(crate) fn cheat_play_pick(&self, archive: &Path) -> PlayPick {
        self.cheat_play_pick
            .as_ref()
            .filter(|(path, _)| path == archive)
            .map(|(_, pick)| pick.clone())
            .unwrap_or_default()
    }

    /// Takes over what Play's plan says for `archive`, when it is the game the
    /// readiness belongs to. `shown` is the launch input the window already
    /// has (built once and remembered, never built here); without one (Classic)
    /// the plan is built now. While there is no plan yet (the game is still
    /// being read) the last pick stands; it is checked again before anything is
    /// written.
    pub(crate) fn take_play_pick(
        &mut self,
        archive: &Path,
        shown: Option<&launch_readiness_page::LaunchReadinessInput>,
    ) {
        if self.archive_context.focused.as_deref() != Some(archive) {
            return;
        }
        let built;
        let input = match shown {
            Some(input) => input,
            None => {
                let live = match &self.state {
                    LoadState::Ready(data) => Some(data.as_ref()),
                    LoadState::Loading { previous, .. } => previous.as_deref(),
                    LoadState::Error(_) => None,
                };
                built = self.build_shown_launch_readiness_input(live);
                &built
            }
        };
        if let Some(pick) = PlayPick::from_input(input) {
            self.cheat_play_pick = Some((archive.to_path_buf(), pick));
        }
    }

    /// The game's own check failed: a finished "no", not a wait.
    pub(crate) fn note_play_check_failed(&mut self, archive: &Path, why: &str) {
        if self.archive_context.focused.as_deref() == Some(archive) {
            self.cheat_play_pick = Some((
                archive.to_path_buf(),
                PlayPick::cannot_start(&format!("Its check failed ({why}).")),
            ));
        }
    }

    /// Gives the open cheats workflow Play's pick for its game.
    pub(super) fn refresh_cheat_play_pick(
        &mut self,
        shown: Option<&launch_readiness_page::LaunchReadinessInput>,
    ) {
        let Some(archive) = self
            .cheat_workflow
            .as_ref()
            .filter(|workflow| workflow.adapter == CheatEmulatorAdapter::RetroArch)
            .map(|workflow| workflow.archive_path.clone())
        else {
            return;
        };
        self.take_play_pick(&archive, shown);
        let pick = self.cheat_play_pick(&archive);
        if let Some(workflow) = self.cheat_workflow.as_mut() {
            workflow.routing.plays = pick;
        }
    }
}

#[cfg(test)]
#[path = "play_pick_tests.rs"]
mod tests;
