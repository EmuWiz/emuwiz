//! Emulator Setup's program choice for the native emulators whose setup is
//! their own setup file (Atari800, Caprice32), and for the two a person
//! unpacks anywhere (FreeJ2ME-Plus, PumpkinOS).
//!
//! None is in [`crate::emulator_setup_overrides`]: their program is not a
//! discovery-root override but the `executable` field of the emulator's own
//! setup, which the Launch page's setup panel already edits ("Use this
//! program"). This card control writes that same field through the same
//! checks, so a program that is not on `PATH` can be chosen before any game
//! offers the emulator. Once chosen, the emulator becomes a (blocked)
//! candidate and the rest of its setup (machine, ROMs, version check,
//! consent) is completed on a game's Launch page, where it always was.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError};

use eframe::egui;

use archivefs_core::launch::pocket::{self, PocketSystem};

use crate::ui::{components as widgets, theme};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeProgram {
    Atari800,
    Caprice32,
    Pocket(PocketSystem),
}

impl NativeProgram {
    pub(crate) fn for_adapter(adapter_id: &str) -> Option<Self> {
        match adapter_id {
            "atari800" if cfg!(target_os = "linux") => Some(Self::Atari800),
            "caprice32" if cfg!(target_os = "linux") => Some(Self::Caprice32),
            _ => PocketSystem::ALL
                .into_iter()
                .find(|system| cfg!(target_os = "linux") && system.adapter_id() == adapter_id)
                .map(Self::Pocket),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Atari800 => "Atari800",
            Self::Caprice32 => "Caprice32",
            Self::Pocket(system) => system.emulator(),
        }
    }

    /// What is searched when nothing was chosen.
    fn searched(self) -> &'static str {
        match self {
            Self::Pocket(_) => "in ~/Applications, ~/.local/share and /opt",
            _ => "on PATH",
        }
    }

    fn note(self) -> &'static str {
        match self {
            Self::Pocket(PocketSystem::Phone) => {
                "Choose freej2me_plus.jar from the unpacked download. Nothing else needs setting up."
            }
            Self::Pocket(PocketSystem::Palm) => {
                "Choose the program \"pumpkin\" inside the unpacked folder. Nothing else needs setting up."
            }
            _ => LAUNCH_PAGE_NOTE,
        }
    }

    fn selected(self) -> Option<PathBuf> {
        #[cfg(target_os = "linux")]
        {
            match self {
                Self::Atari800 => crate::launch_readiness_page::atari800::selected_program(),
                Self::Caprice32 => crate::launch_readiness_page::caprice32::selected_program(),
                Self::Pocket(system) => pocket::selected_program(system),
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            None
        }
    }

    /// Saves `path` as this emulator's program, with the emulator's own
    /// checks (absolute, a real file, not reached through a link).
    pub(crate) fn select(self, path: PathBuf) -> Result<String, String> {
        #[cfg(target_os = "linux")]
        {
            match self {
                Self::Atari800 => crate::launch_readiness_page::atari800::select_program(path),
                Self::Caprice32 => crate::launch_readiness_page::caprice32::select_program(path),
                Self::Pocket(system) => pocket::select_program(system, &path),
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = path;
            Err(format!(
                "Native {} is available on Linux only.",
                self.name()
            ))
        }
    }
}

/// The card's in-flight save and its last message. One save at a time.
#[derive(Debug, Default)]
pub(crate) struct NativeProgramState {
    saving: Option<(NativeProgram, Receiver<Result<String, String>>)>,
    message: Option<(NativeProgram, String)>,
}

pub(crate) const LAUNCH_PAGE_NOTE: &str = "The machine, ROMs and the rest of this emulator's setup are completed on a game's Launch page: open the game and choose Play, or Set up emulator.";

/// The program row on an Atari800 or Caprice32 card.
pub(crate) fn show(ui: &mut egui::Ui, program: NativeProgram, state: &mut NativeProgramState) {
    if let Some((saving, receiver)) = &state.saving {
        match receiver.try_recv() {
            Ok(result) => {
                state.message = Some((*saving, result.unwrap_or_else(|error| error)));
                state.saving = None;
            }
            Err(TryRecvError::Empty) => {
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(100));
            }
            Err(TryRecvError::Disconnected) => {
                state.message = Some((
                    *saving,
                    "The program choice was not saved. Nothing was changed; try again.".into(),
                ));
                state.saving = None;
            }
        }
    }
    ui.add_space(theme::SPACE_XS);
    ui.horizontal_wrapped(|ui| {
        ui.strong("Program");
        match program.selected() {
            Some(path) => ui.label(egui::RichText::new(path.display().to_string()).small()),
            None => ui.label(
                egui::RichText::new(format!(
                    "None selected - EmuWiz looks for {} {}",
                    program.name(),
                    program.searched()
                ))
                .small()
                .color(theme::muted(ui)),
            ),
        };
    });
    if let NativeProgram::Pocket(system) = program {
        ui.hyperlink_to("Official download page", system.download_page());
    }
    let busy = state.saving.is_some();
    let slot = egui::Id::new(("native_program_pick", program.name()));
    if widgets::action_button(
        ui,
        format!("Choose {} program…", program.name()),
        widgets::ActionStyle::Secondary,
        !busy,
    )
    .clicked()
    {
        crate::ui::picker::request(
            ui.ctx(),
            slot,
            crate::ui::picker::PickRequest::file(
                &format!("Choose the {} program", program.name()),
                &["*"],
            ),
        );
    }
    if let Some(picked) = crate::ui::picker::take(ui.ctx(), slot) {
        start_select(state, program, picked);
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(50));
    }
    if busy {
        ui.small("Saving…");
    }
    if let Some((shown, message)) = &state.message
        && *shown == program
    {
        ui.label(message.as_str());
    }
    ui.label(
        egui::RichText::new(program.note())
            .small()
            .color(theme::muted(ui)),
    );
}

/// The save reads the program's metadata, which may sit on a sleeping drive:
/// it runs on a worker thread, never in a frame.
fn start_select(state: &mut NativeProgramState, program: NativeProgram, path: PathBuf) {
    if state.saving.is_some() {
        return;
    }
    let (sender, receiver) = std::sync::mpsc::channel();
    state.saving = Some((program, receiver));
    state.message = None;
    #[cfg(test)]
    {
        // Tests use thread-local scratch setup paths: save on this thread.
        let _ = sender.send(program.select(path));
    }
    #[cfg(not(test))]
    std::thread::spawn(move || {
        let _ = sender.send(program.select(path));
    });
}

#[cfg(test)]
#[path = "native_program_tests.rs"]
mod tests;
