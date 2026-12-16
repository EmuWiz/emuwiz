//! Play for Acorn Archimedes, Acorn Electron and Casio Loopy: MAME starts the
//! system's machine with the game's file in the right slot (see
//! `archivefs_core::launch::mame_software`). The system's ROM zip must be in
//! one of MAME's ROM folders; without it the planner blocks the route and the
//! card names the missing zip, so a request only exists when the zip does.

use super::{LaunchCandidate, LaunchPlan, LaunchReadiness, LaunchTarget};
use archivefs_core::launch::mame_software::{configured_rom_paths, spawn_software, start_command};
use archivefs_core::launch::process_spawn::WatchedProcess;
use std::path::PathBuf;

pub(crate) const ADAPTER_ID: &str = "mame_software";

#[derive(Debug, Clone)]
pub(crate) struct Request {
    platform: String,
    media: PathBuf,
    executable: PathBuf,
}

/// The request for a ready candidate, or `None` for any other route.
pub(crate) fn offer_for(plan: &LaunchPlan, candidate: &LaunchCandidate) -> Option<Request> {
    let LaunchTarget::Standalone {
        adapter_id,
        profile_path: Some(executable),
        ..
    } = &candidate.target
    else {
        return None;
    };
    if *adapter_id != ADAPTER_ID
        || candidate.readiness != LaunchReadiness::Ready
        || !candidate.blockers.is_empty()
        || !candidate.warnings.is_empty()
        || candidate.content.requires_mount
    {
        return None;
    }
    let platform = plan.platform_id.clone()?;
    archivefs_core::launch::mame_software::machine_for_platform(&platform)?;
    Some(Request {
        platform,
        media: candidate.content.resolved_path.clone()?,
        executable: executable.clone(),
    })
}

impl Request {
    pub(crate) fn key(&self) -> (PathBuf, String) {
        (self.media.clone(), "mame".into())
    }

    /// Re-reads the ROM folders at the click, checks every file again and
    /// starts MAME. Nothing is written.
    pub(crate) fn execute(self) -> Result<WatchedProcess, String> {
        let folders = std::env::var_os("HOME")
            .map(PathBuf::from)
            .map(|home| configured_rom_paths(&home))
            .unwrap_or_default();
        let command = start_command(&self.platform, &self.media, &self.executable, &folders)?;
        spawn_software(&command).map_err(|error| format!("MAME could not be started: {error}"))
    }
}
