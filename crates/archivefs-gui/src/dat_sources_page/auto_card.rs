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
}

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

    #[cfg(test)]
    pub(super) fn message(&self) -> Option<&str> {
        self.message.as_deref()
    }

    /// `list` is the saved catalogue list.
    pub(super) fn show(&mut self, ui: &mut egui::Ui, list: &Path) {
        let Ok(state_path) = auto_catalogues::default_state_path() else {
            return;
        };
        if self
            .loaded
            .is_none_or(|at| at.elapsed() > Duration::from_secs(10))
        {
            match AutoState::load(&state_path) {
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
        let mut undo_key = None;
        ui.group(|ui| {
            let mut enabled = state.enabled;
            if ui
                .checkbox(&mut enabled, "Add compatible catalogues automatically")
                .on_hover_text(
                    "Once per session EmuWiz may add a catalogue list for a system you own when its provider allows an automatic download and it lists the file formats you actually have. Each addition is reported in Activity and can be undone here. Redump data is never fetched automatically.",
                )
                .changed()
            {
                state.enabled = enabled;
                match AutoState::update(&state_path, |fresh| fresh.enabled = enabled) {
                    Ok(()) => self.message = None,
                    Err(error) => self.message = Some(error.to_string()),
                }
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
        if let Some(key) = undo_key {
            self.start_undo(&state_path, list, key, ui.ctx());
        }
    }
}
