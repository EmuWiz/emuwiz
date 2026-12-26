//! BBC Micro launch through beebjit (see `archivefs_core::launch::beebjit`).

use super::*;
use archivefs_core::launch::process_spawn::WatchedProcess;

pub(crate) const LIMITATION: &str = "Runs as a BBC Model B with 16K sideways RAM. Saves go onto a private copy of the disc that EmuWiz keeps for this game; your game file is never written.";

#[derive(Clone)]
pub(crate) struct Request {
    path: PathBuf,
    sha256: String,
    verified: bool,
}

impl Request {
    pub(crate) fn new(path: PathBuf, sha256: String, verified: bool) -> Self {
        Self {
            path,
            sha256,
            verified,
        }
    }

    /// Short status: a catalogue match and a person's choice read differently.
    pub(crate) fn status_label(&self) -> &'static str {
        if self.verified {
            "Ready, game verified"
        } else {
            "Ready, game not identified"
        }
    }

    pub(crate) fn key(&self) -> (PathBuf, String) {
        (self.path.clone(), "beebjit".into())
    }

    pub(crate) fn execute(self) -> Result<WatchedProcess, String> {
        archivefs_core::launch::beebjit::launch(&self.path, &self.sha256)
            .map_err(|error| format!("beebjit was not started: {error}"))
    }
}

pub(super) fn show_running(ui: &mut egui::Ui, process: &WatchedProcess) {
    ui.small(format!("beebjit running · PID {}", process.pid));
    ui.small("Shift+F12 restarts the disc. What the game saves to its disc is written at once to the copy EmuWiz keeps; your game file is never written.");
}

pub(super) fn show_exited(ui: &mut egui::Ui, process: &mut WatchedProcess) {
    if let Some(report) = process.poll() {
        ui.label(super::exit_line("beebjit", report));
    }
}

pub(super) fn exit_failure(
    report: &archivefs_core::launch::process_spawn::ProcessExitReport,
) -> Option<String> {
    match &report.status {
        Ok(status) if status.success() => None,
        _ => super::exit_failure_text("beebjit", report),
    }
}
