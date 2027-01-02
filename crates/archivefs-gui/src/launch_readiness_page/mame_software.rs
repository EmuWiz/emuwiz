//! Play for Acorn Archimedes, Acorn Electron and Casio Loopy: MAME starts the
//! system's machine with the game's file in the right slot (see
//! `archivefs_core::launch::mame_software`). The system's ROM zip must be in
//! one of MAME's ROM folders; without it the planner blocks the route and the
//! card names the missing zip, so a request only exists when the zip does.

use super::{LaunchCandidate, LaunchPlan, LaunchReadiness, LaunchTarget};
use archivefs_core::launch::LaunchWarningKind;
use archivefs_core::launch::mame_software::{configured_rom_paths, spawn_software, start_command};
use archivefs_core::launch::process_spawn::WatchedProcess;
use std::path::PathBuf;

pub(crate) const ADAPTER_ID: &str = "mame_software";

#[derive(Debug, Clone)]
pub(crate) struct Request {
    platform: String,
    media: PathBuf,
    executable: PathBuf,
    game_key: String,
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
        || candidate.readiness == LaunchReadiness::Blocked
        || !candidate.blockers.is_empty()
        // That the game is not identified is shown on the card, not a reason
        // to refuse it; anything else is.
        || candidate
            .warnings
            .iter()
            .any(|warning| warning.kind != LaunchWarningKind::IdentityUnverified)
        || candidate.content.requires_mount
        || archivefs_core::launch::is_staged_provenance(&candidate.content.provenance)
    {
        return None;
    }
    let platform = plan.platform_id.clone()?;
    archivefs_core::launch::mame_software::machine_for_platform(&platform)?;
    Some(Request {
        platform,
        media: candidate.content.resolved_path.clone()?,
        executable: executable.clone(),
        game_key: plan.game_key.clone()?,
    })
}

impl Request {
    pub(crate) fn key(&self) -> (PathBuf, String) {
        (self.media.clone(), "mame".into())
    }

    /// Re-reads the ROM folders at the click, checks every file again and
    /// starts MAME. Nothing is written.
    pub(crate) fn execute(self) -> Result<WatchedProcess, String> {
        use archivefs_core::launch::unverified_media::{
            is_unverified_key, platform_media_identity_fresh,
        };
        if is_unverified_key(&self.game_key)
            && platform_media_identity_fresh(&self.media, &self.platform)
                .is_none_or(|now| now.game_key != self.game_key)
        {
            return Err(
                "The game file changed since EmuWiz checked it, so it was not started. Press Check again."
                    .into(),
            );
        }
        let folders = std::env::var_os("HOME")
            .map(PathBuf::from)
            .map(|home| configured_rom_paths(&home))
            .unwrap_or_default();
        let command = start_command(&self.platform, &self.media, &self.executable, &folders)?;
        spawn_software(&command).map_err(|error| format!("MAME could not be started: {error}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::launch::unverified_media::platform_media_identity_fresh;
    use archivefs_core::launch::{
        CandidatePreference, FirmwareReadiness, LaunchContainerKind, LaunchContentRef,
        LaunchPlanSummary,
    };
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn an_unidentified_game_starts_with_its_warning_and_never_once_it_changed() {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path().join("Air-Sea Battle (Europe).bin");
        std::fs::write(&game, [1; 2048]).unwrap();
        let started = dir.path().join("started");
        let program = dir.path().join("mame");
        std::fs::write(
            &program,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n",
                started.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let identity = platform_media_identity_fresh(&game, "VC 4000").unwrap();
        let mut plan = LaunchPlan {
            platform_id: Some("VC 4000".into()),
            game_key: Some(identity.game_key),
            candidates: vec![LaunchCandidate {
                target: LaunchTarget::Standalone {
                    adapter_id: ADAPTER_ID,
                    profile_id: "mame_software".into(),
                    profile_path: Some(program),
                },
                content: LaunchContentRef {
                    kind: None,
                    container: Some(LaunchContainerKind::PlainFile),
                    resolved_path: Some(game.clone()),
                    requires_mount: false,
                    provenance: String::new(),
                },
                firmware: FirmwareReadiness::NotRequired,
                blockers: Vec::new(),
                warnings: Vec::new(),
                readiness: LaunchReadiness::Ready,
                preference: CandidatePreference::Undetermined,
            }],
            summary: LaunchPlanSummary::default(),
            media_topology: None,
        };
        use crate::emulator_setup::unverified_media::{
            SystemBasis, apply_warning_except, rechecks_key_at_play,
        };
        apply_warning_except(&mut plan, SystemBasis::FolderName, None, &|candidate| {
            rechecks_key_at_play(candidate)
        });
        assert_eq!(
            plan.candidates[0].readiness,
            LaunchReadiness::ReadyWithWarnings
        );
        let request = offer_for(&plan, &plan.candidates[0]).expect("Play is offered");

        std::fs::write(&game, [2; 2048]).unwrap();
        let refused = request.clone().execute().err().expect("the file changed");
        assert!(refused.contains("changed"), "{refused}");
        assert!(!started.exists());

        std::fs::write(&game, [1; 2048]).unwrap();
        let mut process = request.execute().unwrap();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while process.poll().is_none() && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let arguments = std::fs::read_to_string(&started).unwrap();
        assert!(
            arguments.ends_with(&format!("vc4000\n-cart\n{}\n", game.display())),
            "{arguments}"
        );
    }
}
