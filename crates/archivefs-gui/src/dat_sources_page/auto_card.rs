//! "Add compatible catalogues automatically": the visible opt-out and the
//! list of catalogues EmuWiz added on its own, each with an Undo. The
//! automatic additions themselves are made by the AUTODAT worker (see
//! `gui_v2::dat_auto_update`); this card only shows them and switches the
//! setting. Undo unregisters a list; it never deletes a result or a file.
use archivefs_core::dat::auto_catalogues::{self, AutoState};
use eframe::egui;
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Controller {
    state: Option<AutoState>,
    loaded: Option<Instant>,
    message: Option<String>,
}

impl Controller {
    /// Returns the catalogue files whose Undo was pressed, once, so the page
    /// can take them out of its catalogue list.
    pub(super) fn show(&mut self, ui: &mut egui::Ui, registry: PathBuf) -> Vec<PathBuf> {
        let mut undone = Vec::new();
        let Ok(state_path) = auto_catalogues::default_state_path() else {
            return undone;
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
            return undone;
        };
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
            let mut undo_key = None;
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
                    if ui.button("Undo").clicked() {
                        undo_key = Some(added.list_key.clone());
                    }
                });
            }
            if let Some(key) = undo_key {
                match auto_catalogues::undo(&state_path, &registry, &key) {
                    Ok(added) => {
                        undone.push(added.dat_path);
                        self.loaded = None;
                        self.message = Some(format!(
                            "{} was removed from your catalogues. Your saved results are kept.",
                            added.label
                        ));
                    }
                    Err(error) => self.message = Some(error.to_string()),
                }
            }
            if let Some(message) = &self.message {
                ui.label(message);
            }
        });
        undone
    }
}
