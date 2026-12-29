//! "Get WHDLoad names": the Sources page's one control for the WHDLoad list.
//!
//! The button fetches the project's one file once, in the background, through
//! the shared managed-source store (conditional request, size ceiling, the JSON
//! read before it replaces the old copy). There is no schedule: it runs only
//! when pressed. The names describe an Amiga install; they never verify it.

use std::sync::mpsc::{Receiver, TryRecvError, channel};

use archivefs_core::identity_source::managed_snapshot::{
    HttpsManagedSourceTransport, ManagedSourceSnapshot,
};
use archivefs_core::identity_source::whdload::names_source::{
    self, LICENCE_LINE, MIN_INSTALLS, PROJECT_URL, SOURCE_URL, UpdateOutcome,
};
use eframe::egui;

type Answer = Result<UpdateOutcome, String>;

#[derive(Default)]
pub(super) struct WhdloadNamesPanel {
    kept: Option<ManagedSourceSnapshot>,
    looked: bool,
    working: Option<Receiver<Answer>>,
    message: Option<String>,
}

/// The words for one finished press.
pub(super) fn outcome_line(outcome: &UpdateOutcome) -> String {
    match outcome {
        UpdateOutcome::Unchanged(_) => {
            "Up to date: the project's file has not changed, so nothing was downloaded.".into()
        }
        UpdateOutcome::Updated(snapshot) => {
            format!("Kept the new list: {}.", names_source::kept_line(snapshot))
        }
    }
}

fn run_update() -> Answer {
    let root = archivefs_core::app_dirs::data_dir().map_err(|e| e.to_string())?;
    let store = names_source::store_in(&root).map_err(|e| e.to_string())?;
    names_source::update(
        &store,
        &HttpsManagedSourceTransport::default(),
        MIN_INSTALLS,
    )
    .map_err(|e| e.to_string())
}

impl WhdloadNamesPanel {
    fn look_at_kept_copy(&mut self) {
        self.looked = true;
        self.kept = archivefs_core::app_dirs::data_dir()
            .ok()
            .and_then(|root| names_source::store_in(&root).ok())
            .and_then(|store| store.active_snapshot().ok().flatten());
    }

    fn poll(&mut self) {
        let Some(receiver) = &self.working else {
            return;
        };
        match receiver.try_recv() {
            Ok(answer) => {
                self.working = None;
                match answer {
                    Ok(outcome) => {
                        self.message = Some(outcome_line(&outcome));
                        if let UpdateOutcome::Updated(_) = &outcome {
                            super::whdload_name_lookup::reload();
                        }
                        self.looked = false;
                    }
                    Err(why) => {
                        self.message = Some(format!(
                            "Not updated: {why}. The copy you have is unchanged."
                        ));
                    }
                }
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.working = None;
                self.message = Some("The update stopped before it finished.".into());
            }
        }
    }

    pub(super) fn show(&mut self, ui: &mut egui::Ui) {
        self.poll();
        if !self.looked {
            self.look_at_kept_copy();
        }
        ui.heading("WHDLoad names (Amiga)");
        ui.label(
            "Optional. A list of WHDLoad installs and their titles from the Amiberry project. \
             EmuWiz uses it to show the title and version of an Amiga install by its name. \
             It names a game; it does not check the file, change its system or rename it.",
        );
        ui.label(format!(
            "Source: {SOURCE_URL} (project page: {PROJECT_URL})."
        ));
        ui.label(LICENCE_LINE);
        match &self.kept {
            Some(snapshot) => {
                ui.label(format!("Your copy: {}.", names_source::kept_line(snapshot)));
            }
            None => {
                ui.label("No copy yet. Amiga installs are simply shown without this extra name.");
            }
        }
        let working = self.working.is_some();
        let label = if self.kept.is_some() {
            "Update"
        } else {
            "Get WHDLoad names"
        };
        if ui
            .add_enabled(!working, egui::Button::new(label))
            .on_hover_text("Fetches the one file now. EmuWiz never does this by itself.")
            .clicked()
        {
            let (sender, receiver) = channel();
            let context = ui.ctx().clone();
            std::thread::spawn(move || {
                let _ = sender.send(run_update());
                context.request_repaint();
            });
            self.working = Some(receiver);
            self.message = Some("Checking the project's file…".into());
        }
        if let Some(message) = &self.message {
            ui.label(message);
        }
        if working {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(300));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot() -> ManagedSourceSnapshot {
        let dir = tempfile::tempdir().unwrap();
        let store = names_source::store_in(dir.path()).unwrap();
        // A snapshot record only needs its fields; the store builds a real one.
        let games: Vec<String> = (0..3)
            .map(|i| format!(r#"{{"filename":"G{i}_v1.0","name":"G {i}"}}"#))
            .collect();
        let body = format!(r#"{{"games":[{}]}}"#, games.join(","));
        let staged = store
            .stage_bytes(body.as_bytes(), Default::default())
            .unwrap();
        let candidate = store
            .validate_candidate(staged, names_source::validate(body.as_bytes(), 1))
            .unwrap();
        candidate.snapshot
    }

    #[test]
    fn the_words_after_a_press_say_what_happened_and_never_claim_verification() {
        let same = outcome_line(&UpdateOutcome::Unchanged(snapshot()));
        assert!(same.contains("nothing was downloaded"), "{same}");
        let new = outcome_line(&UpdateOutcome::Updated(snapshot()));
        assert!(
            new.starts_with("Kept the new list: 3 installs named"),
            "{new}"
        );
        for text in [same, new, LICENCE_LINE.to_string()] {
            assert!(!text.to_ascii_lowercase().contains("verified"), "{text}");
        }
    }

    #[test]
    fn there_is_no_schedule_the_panel_fetches_only_from_its_button() {
        // The panel has no timer and starts no work when drawn: a fresh panel
        // has no receiver, and only `show`'s button branch creates one.
        let panel = WhdloadNamesPanel::default();
        assert!(panel.working.is_none() && panel.message.is_none());
    }
}
