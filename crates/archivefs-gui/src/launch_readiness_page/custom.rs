//! Play with an emulator the player registered themselves
//! ([`archivefs_core::custom_emulator`]).
//!
//! It is one more candidate in the same list as every other emulator (Fix /
//! Play once / Choose another), never picked automatically. The program and
//! the game are checked again when the button is pressed, and the start is one
//! argument list with no shell. EmuWiz starts it and sees it end; it does not
//! know where this emulator keeps saves, cheats or settings (the card says so
//! once, in words).
use super::*;
use archivefs_core::custom_emulator::{CustomEmulator, NOT_KNOWN_SENTENCE};

/// Shown wherever Play with a registered emulator is offered.
pub(crate) const LIMITATION: &str = NOT_KNOWN_SENTENCE;

#[derive(Clone)]
pub(crate) struct Request {
    emulator: CustomEmulator,
    game: PathBuf,
    identity: archivefs_core::launch::process_spawn::CapturedFileIdentity,
    /// The program's own file as offered (a path that is re-pointed at another
    /// program after the offer is not started).
    program: Option<archivefs_core::launch::process_spawn::CapturedFileIdentity>,
}

fn program_identity(
    emulator: &CustomEmulator,
) -> Option<archivefs_core::launch::process_spawn::CapturedFileIdentity> {
    match &emulator.program {
        archivefs_core::custom_emulator::Program::Executable { path } => std::fs::metadata(path)
            .ok()
            .map(|m| archivefs_core::launch::process_spawn::CapturedFileIdentity::capture(&m)),
        archivefs_core::custom_emulator::Program::Flatpak { .. } => None,
    }
}

fn registered(choice_id: &str) -> Result<CustomEmulator, String> {
    archivefs_core::custom_emulator::list()?
        .into_iter()
        .find(|emulator| archivefs_core::custom_emulator::choice_id(&emulator.id) == choice_id)
        .ok_or_else(|| {
            "This emulator is no longer in your list of emulators. Choose another one for this game."
                .to_owned()
        })
}

fn capture(
    path: &Path,
) -> Result<archivefs_core::launch::process_spawn::CapturedFileIdentity, String> {
    let metadata =
        std::fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    Ok(archivefs_core::launch::process_spawn::CapturedFileIdentity::capture(&metadata))
}

impl Request {
    fn offer(plan: &LaunchPlan, candidate: &LaunchCandidate) -> Result<Self, String> {
        let LaunchTarget::Standalone { profile_id, .. } = &candidate.target else {
            return Err("The selected candidate is not a registered emulator.".into());
        };
        let emulator = registered(profile_id)?;
        if candidate.readiness == LaunchReadiness::Blocked || !candidate.blockers.is_empty() {
            let why = match candidate.blockers.first() {
                Some(b) if b.kind != LaunchBlockerKind::ProfileIneligible => b.detail.as_str(),
                _ => {
                    "its program is not there any more. Change it under Emulators, or choose another emulator for this game."
                }
            };
            return Err(format!("{} cannot start this game: {why}", emulator.name));
        }
        if plan.game_key.is_none() || candidate.content.requires_mount {
            return Err("This game is not ready to start yet. Recheck it.".into());
        }
        let game = candidate
            .content
            .resolved_path
            .clone()
            .filter(|path| path.is_absolute())
            .ok_or("No direct game file is available.")?;
        Ok(Self {
            identity: capture(&game)?,
            program: program_identity(&emulator),
            emulator,
            game,
        })
    }

    pub(crate) fn key(&self) -> (PathBuf, String) {
        (self.game.clone(), "custom".into())
    }

    /// The program is read from the list again, and the game must be the very
    /// file that was offered.
    pub(crate) fn execute(
        self,
    ) -> Result<archivefs_core::launch::process_spawn::WatchedProcess, String> {
        let current = registered(&archivefs_core::custom_emulator::choice_id(
            &self.emulator.id,
        ))?;
        if current != self.emulator {
            return Err(archivefs_core::launch::stop_cause::refused(
                archivefs_core::launch::stop_cause::StopCause::EmulatorChanged,
                format!(
                    "{} was changed after this offer. Recheck the game.",
                    current.name
                ),
            ));
        }
        if program_identity(&current) != self.program {
            return Err(archivefs_core::launch::stop_cause::refused(
                archivefs_core::launch::stop_cause::StopCause::EmulatorChanged,
                format!(
                    "The program for {} changed after this offer. Recheck the game.",
                    current.name
                ),
            ));
        }
        if capture(&self.game)? != self.identity {
            return Err(archivefs_core::launch::stop_cause::refused(
                archivefs_core::launch::stop_cause::StopCause::GameFileChanged,
                "The game file changed after this offer. Recheck the game.",
            ));
        }
        archivefs_core::launch::custom_start::start(&current, &self.game)
    }

    fn name(&self) -> &str {
        &self.emulator.name
    }
}

pub(super) fn offer_for(
    plan: &LaunchPlan,
    candidate: &LaunchCandidate,
) -> Option<Result<Request, String>> {
    matches!(
        &candidate.target,
        LaunchTarget::Standalone {
            adapter_id: archivefs_core::launch::CUSTOM_STANDALONE_ADAPTER,
            ..
        }
    )
    .then(|| Request::offer(plan, candidate))
}

pub(super) fn show_offer(
    ui: &mut egui::Ui,
    state: &mut StandaloneLaunchState,
    offer: Result<Request, String>,
) {
    ui.add_space(6.0);
    match offer {
        Ok(request) => {
            ui.small(format!("{} (an emulator you added)", request.name()));
            ui.small(LIMITATION);
            super::show_standalone_launch_action(
                ui,
                state,
                StandaloneLaunchRequest::Custom(request),
            );
        }
        Err(reason) => {
            ui.colored_label(ui.visuals().warn_fg_color, reason);
        }
    }
}

pub(super) fn show_running(
    ui: &mut egui::Ui,
    process: &archivefs_core::launch::process_spawn::WatchedProcess,
) {
    ui.small(format!("Your emulator is running · PID {}", process.pid));
    ui.small("Starting the process does not prove the game ran.");
}

pub(super) fn show_exited(
    ui: &mut egui::Ui,
    process: &mut archivefs_core::launch::process_spawn::WatchedProcess,
) {
    if let Some(report) = process.poll() {
        ui.label(super::exit_line("Your emulator", report));
    }
}

pub(super) fn exit_failure(
    report: &archivefs_core::launch::process_spawn::ProcessExitReport,
) -> Option<String> {
    match &report.status {
        Ok(status) if status.success() => None,
        _ => Some(super::exit_line("Your emulator", report)),
    }
}
