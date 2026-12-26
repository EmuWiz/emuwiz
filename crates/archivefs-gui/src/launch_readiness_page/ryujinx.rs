//! Nintendo Switch launch through Ryujinx (see `archivefs_core::launch::ryujinx`).

use super::*;
use archivefs_core::launch::process_spawn::WatchedProcess;
use archivefs_core::launch::ryujinx;

pub(crate) const LIMITATION: &str = "Ryujinx starts the game from where it is; your game file is never written or copied. EmuWiz does not read Switch keys, firmware or game content, so whether this game runs is for Ryujinx to say.";

/// What the shared launch state tracks a started game under.
pub(super) const PLAY_KEY: &str = ryujinx::ADAPTER_ID;
/// Ryujinx opened by itself for setup is tracked apart from a game, so Play
/// is a fresh action once the keys are there.
pub(super) const SETUP_KEY: &str = "ryujinx-setup";

#[derive(Clone)]
enum What {
    /// Start the offered game after every check is repeated.
    Play(Box<ryujinx::Offer>),
    /// Open Ryujinx by itself so keys and firmware can be installed there.
    Setup,
}

#[derive(Clone)]
pub(crate) struct Request {
    path: PathBuf,
    what: What,
    verified: bool,
}

impl Request {
    pub(crate) fn play(offer: ryujinx::Offer, verified: bool) -> Self {
        Self {
            path: offer.game.content.row.clone(),
            what: What::Play(Box::new(offer)),
            verified,
        }
    }

    pub(crate) fn setup(path: PathBuf) -> Self {
        Self {
            path,
            what: What::Setup,
            verified: false,
        }
    }

    pub(super) fn is_setup(&self) -> bool {
        matches!(self.what, What::Setup)
    }

    /// Short status: a catalogue match and an unidentified file read differently.
    pub(crate) fn status_label(&self) -> &'static str {
        if self.verified {
            "Ready, game verified"
        } else {
            "Ready, game not identified"
        }
    }

    pub(crate) fn key(&self) -> (PathBuf, String) {
        let key = if self.is_setup() { SETUP_KEY } else { PLAY_KEY };
        (self.path.clone(), key.into())
    }

    pub(crate) fn execute(self) -> Result<WatchedProcess, String> {
        match self.what {
            What::Play(offer) => ryujinx::launch(&offer),
            What::Setup => ryujinx::open_for_setup(),
        }
        .map_err(|error| format!("Ryujinx was not started: {error}"))
    }
}

/// The button for starting the same thing again after it has ended.
pub(super) fn again_label(adapter: &str) -> Option<&'static str> {
    match adapter {
        PLAY_KEY => Some("Play in Ryujinx again (recheck)"),
        SETUP_KEY => Some("Open Ryujinx again"),
        _ => None,
    }
}

/// Play, or (without keys) the way into Ryujinx to install them. While
/// Ryujinx is still open from setting it up, a game is not started on top.
pub(super) fn show_action(ui: &mut egui::Ui, state: &mut StandaloneLaunchState, request: Request) {
    let setting_up = state.is_active()
        && matches!(&state.tracked, Some((_, adapter, _)) if adapter == SETUP_KEY);
    if request.is_setup() {
        ui.small("Ryujinx opens by itself. Install your keys (and firmware) there, close it, and Play appears here.");
    } else if setting_up {
        ui.label("Ryujinx is still open from setting it up. Close it, then choose Play.");
        return;
    }
    show_standalone_launch_action(ui, state, StandaloneLaunchRequest::Ryujinx(request));
}

pub(super) fn show_running(ui: &mut egui::Ui, process: &WatchedProcess) {
    ui.small(format!("Ryujinx running · PID {}", process.pid));
    ui.small("Your game file is never written. Saves stay in Ryujinx's own profile.");
}

pub(super) fn show_exited(ui: &mut egui::Ui, process: &mut WatchedProcess) {
    if let Some(report) = process.poll() {
        ui.label(super::exit_line("Ryujinx", report));
    }
}

pub(super) fn exit_failure(
    report: &archivefs_core::launch::process_spawn::ProcessExitReport,
) -> Option<String> {
    match &report.status {
        Ok(status) if status.success() => None,
        _ => super::exit_failure_text("Ryujinx", report),
    }
}
