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

/// The RetroArch copy and core Play picked for a game. Empty while Play has
/// not settled on one, or uses another emulator.
#[derive(Debug, Clone, Default)]
pub(crate) struct PlayPick(Option<Box<LaunchCandidate>>);

/// The same pick when it starts the same copy and core: a changed warning on
/// the plan is not another pick.
impl PartialEq for PlayPick {
    fn eq(&self, other: &Self) -> bool {
        self.0.as_ref().map(|c| &c.target) == other.0.as_ref().map(|c| &c.target)
    }
}
impl Eq for PlayPick {}

impl PlayPick {
    fn of(candidate: Option<&LaunchCandidate>) -> Self {
        Self(
            candidate
                .filter(|c| matches!(c.target, LaunchTarget::RetroArchCore { .. }))
                .cloned()
                .map(Box::new),
        )
    }

    pub(crate) fn core(&self) -> Option<&str> {
        match &self.0.as_ref()?.target {
            LaunchTarget::RetroArchCore { core_stem, .. } => Some(core_stem),
            LaunchTarget::Standalone { .. } => None,
        }
    }

    /// The picked copy among the usable profiles of the cheats page.
    pub(crate) fn profile_id(&self, discovery: &RetroArchCheatSetupDiscovery) -> Option<String> {
        let LaunchTarget::RetroArchCore { profile, .. } = &self.0.as_ref()?.target else {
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
/// saved choice and the folders again, so call it from a worker.
// Tests pass their own answer: this one reads the person's own folders.
#[cfg_attr(test, allow(dead_code))]
pub(crate) fn plays_here(target: &Target) -> Result<(), String> {
    match &target.plays.0 {
        Some(candidate) => same_as_play(target, &installation_for_play(candidate)),
        None => only_copy(
            target,
            &archivefs_core::cheat_finder::native_export::only_retroarch()?,
        ),
    }
}

/// Play has not settled on a RetroArch, so only the one there is will do.
fn only_copy(target: &Target, settings_file: &Path) -> Result<(), String> {
    if target.configuration.as_deref() == Some(settings_file) {
        return Ok(());
    }
    Err(
        "This is no longer the RetroArch EmuWiz uses, so nothing was changed. Look for \
         RetroArch again on this page, then try again."
            .into(),
    )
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

    /// Takes over what Play's plan says for the game on the cheats page. While
    /// there is no plan (the game is still being read) the last pick stands;
    /// it is checked again before anything is written.
    pub(super) fn refresh_cheat_play_pick(&mut self) {
        let Some(archive) = self
            .cheat_workflow
            .as_ref()
            .filter(|workflow| workflow.adapter == CheatEmulatorAdapter::RetroArch)
            .map(|workflow| workflow.archive_path.clone())
        else {
            return;
        };
        if self.archive_context.focused.as_deref() == Some(archive.as_path()) {
            let live = match &self.state {
                LoadState::Ready(data) => Some(data.as_ref()),
                LoadState::Loading { previous, .. } => previous.as_deref(),
                LoadState::Error(_) => None,
            };
            if let launch_readiness_page::LaunchReadinessInput::Plan { plan, .. } =
                self.build_launch_readiness_input(live)
            {
                let pick = PlayPick::of(
                    crate::gui_v2::launch_readiness_summary::selected_candidate(&plan),
                );
                self.cheat_play_pick = Some((archive.clone(), pick));
            }
        }
        let pick = self.cheat_play_pick(&archive);
        if let Some(workflow) = self.cheat_workflow.as_mut() {
            workflow.routing.plays = pick;
        }
    }
}

#[cfg(test)]
#[path = "play_pick_tests.rs"]
mod tests;
