//! Native ScummVM launch preflight and execution for extracted game folders.
//!
//! Preflight re-runs the installed ScummVM detector against the selected
//! folder, then rebuilds the structured command from that fresh evidence.
//! Spawning delegates to the shared direct-argv process watcher; no shell is
//! ever involved. Trainer preflight reads the caller's EmuWiz-owned target
//! configuration; it never rewrites it or changes its savepath. ScummVM itself
//! may persist metadata to that configuration during the actual launch.

use std::fs;
use std::path::PathBuf;

use crate::game_identity::inspect_scummvm_directory_with_executable;
use crate::launch::evidence_bridge::canonical_identity_from_game_report;
use crate::launch::planning::CanonicalIdentityStatus;
use crate::launch::process_spawn::{self, PreparedProcessCommand, WatchedProcess};
use crate::launch::scummvm_command::{
    ScummVmCommand, ScummVmTrainerLaunchBinding, build_scummvm_command_plan_with_trainer,
    resolve_scummvm_native_launch_binding_at,
};

mod inherit;
mod trainer_config;
pub mod trainer_profile;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScummVmLaunchRequest {
    pub selected_game_folder: PathBuf,
    pub expected_game_key: String,
    pub expected_executable: PathBuf,
    pub trainer: Option<ScummVmTrainerLaunchBinding>,
    /// What the row led to when the game was offered (see
    /// [`crate::launch::linked_content::resolve_launch_content`]). When set,
    /// a row that leads anywhere else at the click is refused, even if the
    /// game found there looks the same. `None`: not captured.
    pub offered_content: Option<crate::launch::linked_content::LaunchContent>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScummVmLaunchPreflightErrorKind {
    ContentPathNotAbsolute,
    ContentNotFound,
    ContentIsSymlink,
    ContentNotDirectory,
    ContentUnreadable,
    IdentityUnresolved,
    IdentityMismatch,
    ScummVmGameIdUnavailable,
    BindingUnavailable,
    BindingDrift,
    CommandBlocked,
    CommandMissing,
    TrainerConfigurationInvalid,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScummVmLaunchPreflightError {
    pub kind: ScummVmLaunchPreflightErrorKind,
    pub detail: String,
}

fn error(
    kind: ScummVmLaunchPreflightErrorKind,
    detail: impl Into<String>,
) -> ScummVmLaunchPreflightError {
    ScummVmLaunchPreflightError {
        kind,
        detail: detail.into(),
    }
}

#[derive(Debug)]
pub enum ScummVmLaunchSpawnError {
    Spawn(std::io::Error),
}

#[derive(Debug)]
pub enum ScummVmLaunchExecutionError {
    Preflight(ScummVmLaunchPreflightError),
    Spawn(ScummVmLaunchSpawnError),
}

impl From<ScummVmLaunchPreflightError> for ScummVmLaunchExecutionError {
    fn from(value: ScummVmLaunchPreflightError) -> Self {
        Self::Preflight(value)
    }
}

impl From<ScummVmLaunchSpawnError> for ScummVmLaunchExecutionError {
    fn from(value: ScummVmLaunchSpawnError) -> Self {
        Self::Spawn(value)
    }
}

/// Revalidates the selected folder, detector evidence, and executable before
/// returning the command that may be spawned. The expected executable is
/// checked exactly, preventing silent substitution after readiness inspection.
pub fn preflight_scummvm_launch(
    request: &ScummVmLaunchRequest,
) -> Result<ScummVmCommand, ScummVmLaunchPreflightError> {
    if !request.selected_game_folder.is_absolute() {
        return Err(error(
            ScummVmLaunchPreflightErrorKind::ContentPathNotAbsolute,
            "ScummVM game folder must be an absolute path",
        ));
    }
    // A game folder reached through a library link (the folder itself, or a
    // linked folder above it) is resolved once through the shared link gate.
    // Every check below, the detector and ScummVM itself then use the real
    // folder, exactly as for an unlinked game. ScummVM keeps saves by game
    // ID in its own save path, so they do not depend on the folder's path.
    let launch_content = resolve_linked_content(&request.selected_game_folder)?;
    if request
        .offered_content
        .as_ref()
        .is_some_and(|offered| *offered != launch_content)
    {
        return Err(error(
            ScummVmLaunchPreflightErrorKind::ContentIsSymlink,
            "the game folder leads somewhere else than when it was offered; check it again",
        ));
    }
    let folder = &launch_content.real;
    let metadata = fs::symlink_metadata(folder).map_err(|io_error| {
        error(
            ScummVmLaunchPreflightErrorKind::ContentNotFound,
            format!("game folder is unavailable: {io_error}"),
        )
    })?;
    if metadata.file_type().is_symlink() {
        return Err(error(
            ScummVmLaunchPreflightErrorKind::ContentIsSymlink,
            "ScummVM game folder is a symlink",
        ));
    }
    if !metadata.is_dir() {
        return Err(error(
            ScummVmLaunchPreflightErrorKind::ContentNotDirectory,
            "ScummVM launch requires an extracted game directory",
        ));
    }

    if let Some(trainer) = &request.trainer {
        trainer_config::validate(trainer, &request.expected_game_key, folder)?;
    }

    let binding = resolve_scummvm_native_launch_binding_at(&request.expected_executable)
        .map_err(|detail| error(ScummVmLaunchPreflightErrorKind::BindingUnavailable, detail))?;
    // The drive may be asleep: a launch waits longer than a library scan.
    let report = crate::scummvm_detection::with_launch_patience(|| {
        inspect_scummvm_directory_with_executable(folder, &binding.executable)
    });
    let (identity, facts) = canonical_identity_from_game_report(&report);

    // A damaged game starts from EmuWiz's repaired copy. Its saves stay where
    // they always are, under the game ID.
    let start = crate::text_damage::folder_to_start(folder, &binding.executable)
        .map_err(|detail| error(ScummVmLaunchPreflightErrorKind::ContentUnreadable, detail))?;
    if start.repaired.is_some() && request.trainer.is_some() {
        // A trainer profile names the game's own folder.
        return Err(error(
            ScummVmLaunchPreflightErrorKind::ContentUnreadable,
            "this game starts from a repaired copy, which a trainer profile cannot use; play it without the profile",
        ));
    }

    let command = match (report.verified_scummvm_game_id(), &identity) {
        (Some(verified_id), CanonicalIdentityStatus::Resolved(resolved)) => {
            if resolved.platform_id != "ScummVM"
                || resolved.game_key != request.expected_game_key
                || verified_id != request.expected_game_key
                || !facts.iter().any(|fact| {
                    matches!(fact, crate::launch::input_projection::VerifiedIdentityFact::ScummVmGameId(id) if id == verified_id)
                })
            {
                return Err(error(
                    ScummVmLaunchPreflightErrorKind::IdentityMismatch,
                    "fresh detector identity does not match the user-authorized ScummVM game ID",
                ));
            }
            let command_plan = build_scummvm_command_plan_with_trainer(
                &identity,
                Some(verified_id),
                &start.folder,
                &Ok(binding),
                request.trainer.as_ref(),
            );
            if !command_plan.blockers.is_empty() {
                return Err(error(
                    ScummVmLaunchPreflightErrorKind::CommandBlocked,
                    format!(
                        "ScummVM command plan reported {} blocker(s)",
                        command_plan.blockers.len()
                    ),
                ));
            }
            command_plan.command.ok_or_else(|| {
                error(
                    ScummVmLaunchPreflightErrorKind::CommandMissing,
                    "ScummVM command plan produced no command",
                )
            })?
        }
        (_, CanonicalIdentityStatus::Conflicting) => {
            return Err(error(
                ScummVmLaunchPreflightErrorKind::IdentityMismatch,
                "fresh ScummVM identity conflicted",
            ));
        }
        // Fresh `--detect` found no game ID. A slow drive is waited for
        // (nothing starts; press Play again). A game that HAD a verified ID
        // and that detection can no longer confirm stays refused, as does any
        // trainer launch. Only a game that never had a verified ID (its key
        // is an `unverified:` one) may start on ScummVM's own `--auto-detect`,
        // never as a verified identity and never sharing another game's saves.
        (None, _) => {
            let slow = report
                .evidence
                .iter()
                .any(|evidence| evidence.diagnostic.contains("timed out"));
            if slow {
                return Err(error(
                    ScummVmLaunchPreflightErrorKind::ScummVmGameIdUnavailable,
                    "ScummVM did not finish looking at the game's folder in time (the drive may still be waking up). Nothing was started; press Play again.",
                ));
            }
            if request.trainer.is_some()
                || !crate::launch::unverified_media::is_unverified_key(&request.expected_game_key)
            {
                return Err(error(
                    ScummVmLaunchPreflightErrorKind::ScummVmGameIdUnavailable,
                    "fresh ScummVM detection did not provide a verified engine:game ID",
                ));
            }
            crate::launch::scummvm_command::build_scummvm_unverified_launch_command(
                &start.folder,
                None,
                &binding,
            )
            .map_err(|detail| error(ScummVmLaunchPreflightErrorKind::CommandBlocked, detail))?
        }
        _ => {
            return Err(error(
                ScummVmLaunchPreflightErrorKind::ScummVmGameIdUnavailable,
                "fresh ScummVM detection did not provide a verified engine:game ID",
            ));
        }
    };
    // The row must still lead to the folder that was just checked.
    if resolve_linked_content(&request.selected_game_folder)? != launch_content {
        return Err(error(
            ScummVmLaunchPreflightErrorKind::ContentIsSymlink,
            "the linked game now leads somewhere else; try again",
        ));
    }
    Ok(command)
}

fn resolve_linked_content(
    row: &std::path::Path,
) -> Result<crate::launch::linked_content::LaunchContent, ScummVmLaunchPreflightError> {
    crate::launch::linked_content::resolve_launch_content(row)
        .map_err(|detail| error(ScummVmLaunchPreflightErrorKind::ContentIsSymlink, detail))
}

pub use crate::launch::process_spawn::ProcessExitReport as ScummVmLaunchExitReport;

pub struct LaunchedScummVmProcess {
    pub pid: u32,
    pub command: ScummVmCommand,
    watched: WatchedProcess,
}

impl LaunchedScummVmProcess {
    pub fn poll(&mut self) -> Option<&ScummVmLaunchExitReport> {
        self.watched.poll()
    }

    pub fn is_running(&self) -> bool {
        self.watched.is_running()
    }
}

pub fn spawn_scummvm(
    command: ScummVmCommand,
) -> Result<LaunchedScummVmProcess, ScummVmLaunchSpawnError> {
    // Re-check the native target at the final process boundary too. The CLI
    // path pins the selected folder while its existing savepath is retained.
    if command.arguments.first().is_some_and(|a| a == "-c") {
        let invalid = |detail| {
            ScummVmLaunchSpawnError::Spawn(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                detail,
            ))
        };
        if command.arguments.len() != 5
            || command.arguments[2] != "-p"
            || command.arguments[3] != command.selection.game_folder.as_os_str()
        {
            return Err(invalid("invalid ScummVM trainer command shape".to_string()));
        }
        let target_name = command.arguments[4]
            .to_str()
            .ok_or_else(|| invalid("invalid ScummVM trainer target name".to_string()))?;
        trainer_config::validate(
            &ScummVmTrainerLaunchBinding {
                configuration: PathBuf::from(&command.arguments[1]),
                target_name: target_name.into(),
            },
            &command.selection.game_id,
            &command.selection.game_folder,
        )
        .map_err(|e| invalid(e.detail))?;
    }
    let prepared = PreparedProcessCommand {
        executable: command.executable.clone(),
        arguments: command.arguments.clone(),
        working_directory: command.working_directory.clone(),
    };
    let watched =
        process_spawn::spawn_watched_process(&prepared).map_err(ScummVmLaunchSpawnError::Spawn)?;
    Ok(LaunchedScummVmProcess {
        pid: watched.pid,
        command,
        watched,
    })
}

pub fn preflight_and_launch_scummvm(
    request: &ScummVmLaunchRequest,
) -> Result<LaunchedScummVmProcess, ScummVmLaunchExecutionError> {
    Ok(spawn_scummvm(preflight_scummvm_launch(request)?)?)
}

#[cfg(test)]
mod tests;
