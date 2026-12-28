//! "Add compatible catalogues automatically": the visible opt-out and the
//! list of catalogues EmuWiz added on its own, each with an Undo. The
//! automatic additions themselves are made by the AUTODAT worker (see
//! `gui_v2::dat_auto_update`); this card only shows them and switches the
//! setting. Undo unregisters a list; it never deletes a result or a file.
use archivefs_core::dat::auto_catalogues::{self, AutoState, Undone};
use archivefs_core::dat::sources::ListChange;
use eframe::egui;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Controller {
    state: Option<AutoState>,
    loaded: Option<Instant>,
    message: Option<String>,
    /// An Undo under way.
    undo: Option<Receiver<Undone>>,
    /// The switch was just turned on or off, and that is saved.
    turned: Option<Turned>,
}

pub(super) struct Turned {
    pub(super) on: bool,
    /// To show what comes of it as soon as it is there.
    pub(super) context: egui::Context,
}

const LOOKING: &str = "EmuWiz is looking for catalogues in the background now.";
const WAITING: &str =
    "EmuWiz looks for catalogues once the changes on this page are saved or reverted.";

impl Controller {
    /// Takes the additions `key` names out of the catalogue list at `list`.
    /// It waits for locks (the automatic run may be adding a list), so a
    /// worker does it; [`Self::poll`] has the answer.
    pub(super) fn start_undo(
        &mut self,
        state_path: &Path,
        list: &Path,
        key: String,
        context: &egui::Context,
    ) {
        if self.undo.is_some() {
            return;
        }
        let (sender, receiver) = mpsc::channel();
        self.undo = Some(receiver);
        self.message = Some("Removing it from your catalogues\u{2026}".into());
        let (state_path, list) = (state_path.to_path_buf(), list.to_path_buf());
        let context = context.clone();
        crate::gui_v2::backend::spawn_worker(move || {
            let registry = list.with_file_name("custom_dat_sources.json");
            let _ = sender.send(auto_catalogues::undo(&state_path, &registry, &list, &key));
            context.request_repaint();
        });
    }

    /// Says how an Undo ended, and returns what it changed in the list.
    pub(super) fn poll(&mut self) -> Option<ListChange> {
        let undone = match self.undo.as_ref()?.try_recv() {
            Ok(undone) => Some(undone),
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => None,
        };
        self.undo = None;
        self.loaded = None;
        let result = undone.as_ref().map(|undone| &undone.result);
        self.message = Some(match result {
            Some(Ok(added)) => format!(
                "{} was removed from your catalogues. Your saved results are kept.",
                added.label
            ),
            Some(Err(error)) => format!("The Undo did not finish: {error}"),
            None => "The Undo did not finish. Try it again.".into(),
        });
        undone?.change
    }

    /// Saves the switch. What follows from it is the page's to do.
    pub(super) fn turn(&mut self, state_path: &Path, on: bool, context: &egui::Context) {
        match AutoState::update(state_path, |fresh| fresh.enabled = on) {
            Ok(()) => {
                self.message = on.then(|| LOOKING.into());
                self.turned = Some(Turned {
                    on,
                    context: context.clone(),
                });
            }
            Err(error) => self.message = Some(error.to_string()),
        }
        // What is saved is what the card shows.
        self.loaded = None;
    }

    /// Saves the Redump switch (the libretro mirror's Redump lists alone).
    /// Turning it on asks for a look, like the main switch.
    pub(super) fn turn_redump(&mut self, state_path: &Path, on: bool, context: &egui::Context) {
        match AutoState::update(state_path, |fresh| fresh.redump_enabled = on) {
            Ok(()) => {
                self.message = on.then(|| LOOKING.into());
                self.turned = on.then(|| Turned {
                    on,
                    context: context.clone(),
                });
            }
            Err(error) => self.message = Some(error.to_string()),
        }
        self.loaded = None;
    }

    pub(super) fn take_turned(&mut self) -> Option<Turned> {
        self.turned.take()
    }

    /// The look waits for the page's unsaved changes.
    pub(super) fn waits(&mut self) {
        self.message = Some(WAITING.into());
    }

    /// The look that turning the switch on asked for is over.
    pub(super) fn looked(&mut self, found: bool) {
        if matches!(self.message.as_deref(), Some(LOOKING | WAITING)) {
            self.message = (!found).then(|| {
                "EmuWiz has looked: there is no new catalogue pack in Downloads, and no catalogue whose system it can set for certain.".into()
            });
        }
    }

    #[cfg(test)]
    pub(super) fn message(&self) -> Option<&str> {
        self.message.as_deref()
    }

    /// `list` is the saved catalogue list.
    pub(super) fn show(&mut self, ui: &mut egui::Ui, state_path: &Path, list: &Path) {
        if self
            .loaded
            .is_none_or(|at| at.elapsed() > Duration::from_secs(10))
        {
            match AutoState::load(state_path) {
                Ok(state) => self.state = Some(state),
                Err(error) => self.message = Some(error.to_string()),
            }
            self.loaded = Some(Instant::now());
        }
        let Some(state) = self.state.as_mut() else {
            if let Some(message) = &self.message {
                ui.label(message);
            }
            return;
        };
        let (mut undo_key, mut turned, mut redump_turned) = (None, None, None);
        ui.group(|ui| {
            let mut enabled = state.enabled;
            if ui
                .checkbox(&mut enabled, "Add compatible catalogues automatically")
                .on_hover_text(
                    "Once per session, and when you switch this on, EmuWiz may add a catalogue list for a system you own when its provider allows an automatic download and it lists the file formats you actually have. Each addition is reported in Activity and can be undone here. Redump lists come only from the libretro mirror (never from redump.org) and have their own switch below.",
                )
                .changed()
            {
                state.enabled = enabled;
                turned = Some(enabled);
            }
            let mut redump = state.redump_enabled;
            if ui
                .add_enabled(
                    state.enabled,
                    egui::Checkbox::new(&mut redump, "Keep Redump catalogues up to date automatically"),
                )
                .on_hover_text(
                    "For disc systems you own (CD, DVD and CHD images), EmuWiz may fetch the libretro community's snapshot of the Redump list, one list at a time with a pause between lists and only a few per start. A list that has not changed is not downloaded again. redump.org itself is never contacted. Switch this off to stop only the Redump lists.",
                )
                .changed()
            {
                state.redump_enabled = redump;
                redump_turned = Some(redump);
            }
            for added in state.added.iter().filter(|added| !added.undone) {
                ui.horizontal_wrapped(|ui| {
                    ui.label(format!(
                        "{} ({}, via libretro): {} entries, {}",
                        added.label,
                        added.provider,
                        added.entries,
                        added
                            .formats
                            .iter()
                            .map(|f| format!(".{f}"))
                            .collect::<Vec<_>>()
                            .join(" ")
                    ));
                    let undo = egui::Button::new("Undo");
                    if ui.add_enabled(self.undo.is_none(), undo).clicked() {
                        undo_key = Some(added.list_key.clone());
                    }
                });
            }
            if let Some(message) = &self.message {
                ui.label(message);
            }
        });
        if let Some(on) = turned {
            self.turn(state_path, on, ui.ctx());
        }
        if let Some(on) = redump_turned {
            self.turn_redump(state_path, on, ui.ctx());
        }
        if let Some(key) = undo_key {
            self.start_undo(state_path, list, key, ui.ctx());
        }
    }
}
