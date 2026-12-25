//! Java phone games and Palm OS programs (see `archivefs_core::launch::pocket`).

use super::*;
use archivefs_core::launch::pocket::{self, PocketSystem};
use archivefs_core::launch::process_spawn::WatchedProcess;

const PHONE_LIMITATIONS: &[&str] = &[
    "The game runs sealed off: no internet and no access to your files. That also means no sound and no gamepad for now.",
    "Keys: arrows move, Enter is the middle button, Q and W are the two menu buttons, the number pad is the phone's keypad.",
    "Progress and settings stay between games, in a folder of this game's own. Many games save when you leave their menu, so go back to the main menu first; after a game's own Exit, close the window. Not every phone game works in FreeJ2ME-Plus.",
];
const PALM_LIMITATIONS: &[&str] = &[
    "The game runs sealed off: no internet and no access to your files. That also means no sound for now.",
    "The mouse is the Palm's pen. Progress stays between games, in a folder of this game's own. Close any message in the game before closing its window; a few games keep nothing themselves.",
    "PumpkinOS is an early version: not every Palm program works in it.",
];

#[derive(Clone)]
pub(crate) struct Request {
    system: PocketSystem,
    path: PathBuf,
    sha256: String,
    /// Height of the screen in pixels, to choose the window size.
    screen_height: Option<u32>,
}

impl Request {
    pub(crate) fn new(
        system: PocketSystem,
        path: PathBuf,
        sha256: String,
        screen_height: Option<u32>,
    ) -> Self {
        Self {
            system,
            path,
            sha256,
            screen_height,
        }
    }

    pub(crate) fn limitations(&self) -> Vec<&'static str> {
        match self.system {
            PocketSystem::Phone => PHONE_LIMITATIONS,
            PocketSystem::Palm => PALM_LIMITATIONS,
        }
        .to_vec()
    }

    pub(super) fn label(&self) -> &'static str {
        self.system.emulator()
    }

    pub(crate) fn key(&self) -> (PathBuf, String) {
        (self.path.clone(), self.system.adapter_id().into())
    }

    pub(crate) fn execute(self) -> Result<(PocketSystem, WatchedProcess), String> {
        pocket::launch(&self.path, self.system, &self.sha256, self.screen_height)
            .map(|process| (self.system, process))
            .map_err(|error| format!("{} was not started: {error}", self.system.emulator()))
    }
}

pub(super) fn show_running(ui: &mut egui::Ui, system: PocketSystem, process: &WatchedProcess) {
    ui.small(format!(
        "{} running · PID {}",
        system.emulator(),
        process.pid
    ));
    ui.small("Close its window to stop. Your game file is never written.");
}

pub(super) fn show_exited(ui: &mut egui::Ui, system: PocketSystem, process: &mut WatchedProcess) {
    if let Some(report) = process.poll() {
        ui.label(super::exit_line(system.emulator(), report));
    }
}

pub(super) fn exit_failure(
    system: PocketSystem,
    report: &archivefs_core::launch::process_spawn::ProcessExitReport,
) -> Option<String> {
    match &report.status {
        Ok(status) if status.success() => None,
        _ => super::exit_failure_text(system.emulator(), report),
    }
}
